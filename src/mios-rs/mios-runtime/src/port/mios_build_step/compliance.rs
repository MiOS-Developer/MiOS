// AI-hint: The image's last compliance check (BOOT-02): scans the finished root with oscap, or repairs it with oscap-im, as [compliance] says, and refuses it for failed rules.
// AI-related: Containerfile, tools/native/mios-oscap-gate/src/lib.rs, src/mios-rs/miosd/src/compliance_gate.rs, usr/share/mios/mios.toml [compliance]
use super::Step;
use crate::support::{repr, which, Outcome};
use regex::Regex;
use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
};
use toml::{Table, Value};

pub const STEPS: &[Step] = &[("oscap-im-gate", |args| match gate(args) {
    Ok(code) => code,
    Err(e) => {
        eprintln!("[oscap-im-gate] ERROR: {e}");
        2
    }
})];

const PROFILES: &str = "xccdf_org.ssgproject.content_profile_";

/// What a profile or rule may be named: these names go into XML, paths and command lines.
fn safe(name: &str) -> bool {
    let plain = |c: char| c.is_ascii_alphanumeric() || "_.:-".contains(c);
    !name.is_empty() && name.chars().all(plain)
}

#[derive(Default)]
struct Options {
    toml: String,
    root: Option<String>,
    /// Judge this report instead of scanning.
    arf: Option<String>,
    severity: Option<String>,
    scanner: Option<String>,
    reports: Option<String>,
    /// A missing scanner or datastream passes, with a note: a build without a network has neither.
    allow_missing: bool,
}

fn options(args: &[String]) -> Outcome<Options> {
    let mut found = Options::default();
    let mut args = args.iter();
    while let Some(name) = args.next() {
        if name == "--allow-missing-scap" {
            found.allow_missing = true;
            continue;
        }
        let value = args.next().cloned();
        let value = value.ok_or_else(|| format!("{name}: no such option, or it has no value"))?;
        match name.as_str() {
            "--toml" => found.toml = value,
            "--root" => found.root = Some(value),
            "--arf" => found.arf = Some(value),
            "--severity" => found.severity = Some(value),
            "--scanner-bin" => found.scanner = Some(value),
            "--report-dir" => found.reports = Some(value),
            _ => return Err(format!("no option {name}").into()),
        }
    }
    if found.toml.is_empty() {
        return Err("needs --toml FILE".into());
    }
    Ok(found)
}

struct Config {
    enabled: bool,
    profile: String,
    datastream: String,
    severity_gate: String,
    remediate: bool,
    fetch_remote: bool,
    report_path: String,
    skips: Vec<String>,
}

fn config(path: &str) -> Outcome<Config> {
    let unread = |e: &dyn std::fmt::Display| format!("cannot read SSOT {path}: {e}");
    let text = fs::read_to_string(path).map_err(|e| unread(&e))?;
    let settings: Table = text.parse().map_err(|e| unread(&e))?;
    let none = Table::new();
    let table = match settings.get("compliance") {
        None => &none,
        Some(Value::Table(table)) => table,
        Some(_) => return Err("[compliance] must be a TOML table".into()),
    };
    let word = |key: &str, unset: &str| match table.get(key) {
        None => unset.to_owned(),
        Some(Value::String(text)) => text.trim().to_owned(),
        Some(other) => other.to_string(),
    };
    let on = |key: &str| table.get(key).and_then(Value::as_bool) == Some(true);
    let filled = |key: &str, unset: &str| {
        let word = word(key, unset);
        if word.is_empty() {
            unset.to_owned()
        } else {
            word
        }
    };
    let profile = filled("profile", "standard");
    if !safe(&profile) {
        return Err(format!("invalid [compliance].profile: {}", repr(&profile)?).into());
    }
    let severity_gate = severity(&word("severity_gate", "high"))
        .map_err(|e| format!("invalid [compliance].severity_gate: {e}"))?;
    let mut skips: Vec<String> = vec![];
    let listed = match table.get("oscap_skip_rules") {
        None => &[][..],
        Some(Value::Array(listed)) => listed,
        Some(_) => {
            return Err("[compliance].oscap_skip_rules must be an array of rule ID strings".into())
        }
    };
    for rule in listed {
        let id = rule.as_str().unwrap_or_default().trim();
        if !safe(id) {
            return Err(format!("unsafe rule ID in [compliance].oscap_skip_rules: {rule}").into());
        }
        if !skips.iter().any(|known| known == id) {
            skips.push(id.to_owned());
        }
    }
    Ok(Config {
        enabled: on("enabled"),
        profile,
        datastream: word("datastream", ""),
        severity_gate,
        remediate: on("remediate"),
        fetch_remote: on("fetch_remote_resources"),
        report_path: filled("report_path", "/usr/share/mios/compliance"),
        skips,
    })
}

/// The severity from which a failed rule refuses the image.
fn severity(name: &str) -> Outcome<String> {
    let low = name.trim().to_lowercase();
    if ["any", "low", "medium", "high", "critical"].contains(&low.as_str()) {
        return Ok(low);
    }
    Err(repr(name)?.into())
}

/// A profile that extends the chosen one without the rules the settings skip.
fn tailoring(config: &Config) -> String {
    let base = base_profile(&config.profile);
    let tailored = tailored_profile(&config.profile);
    let skip = |id: &String| format!("    <xccdf:select idref=\"{id}\" selected=\"false\"/>\n");
    let skips: String = config.skips.iter().map(skip).collect();
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<xccdf:Tailoring xmlns:xccdf="http://checklists.nist.gov/xccdf/1.2" id="xccdf_org.mios.tailoring_boot02">
  <xccdf:version time="2026-01-01T00:00:00">1</xccdf:version>
  <xccdf:Profile id="{tailored}" extends="{base}">
    <xccdf:title xml:lang="en-US">MiOS SSOT Compliance Tailoring</xccdf:title>
{skips}  </xccdf:Profile>
</xccdf:Tailoring>
"#
    )
}

fn base_profile(name: &str) -> String {
    if name.starts_with("xccdf_") {
        name.to_owned()
    } else {
        format!("{PROFILES}{name}")
    }
}

fn tailored_profile(name: &str) -> String {
    format!("xccdf_org.mios.tailored_profile_{}", name.replace(':', "_"))
}

#[derive(Debug, PartialEq)]
struct Count {
    gating: usize,
    total: usize,
    skipped: usize,
}

/// The failed rules of a report: those that refuse the image, all, and those the settings skip.
fn count(report: &str, gate: &str, skips: &[String]) -> Outcome<Count> {
    if Regex::new(r"(?i)<!\s*(DOCTYPE|ENTITY)\b")?.is_match(report) {
        return Err("XML DOCTYPE/ENTITY declarations are forbidden".into());
    }
    let fails =
        mios_oscap_gate::failures(report).map_err(|e| format!("malformed XML report: {e}"))?;
    let rank = |severity: &str| match severity {
        "low" => 1,
        "medium" => 2,
        "high" | "critical" => 3,
        _ => 0,
    };
    let total = fails.len();
    let (skipped, kept): (Vec<_>, Vec<_>) = fails
        .into_iter()
        .partition(|fail| skips.contains(&fail.rule));
    let gates = |severity: &str| gate == "any" || rank(severity) >= rank(gate);
    Ok(Count {
        gating: kept.iter().filter(|fail| gates(&fail.severity)).count(),
        total,
        skipped: skipped.len(),
    })
}

/// Prints how many failed rules refuse the image; 1 when there are any.
fn verdict(report: &Path, gate: &str, skips: &[String]) -> Outcome<i32> {
    let text = fs::read_to_string(report).map_err(|e| format!("{}: {e}", report.display()))?;
    let found = count(&text, gate, skips)?;
    println!("{}", found.gating);
    eprintln!(
        "[oscap-im-gate] {} gating fail(s) at/above '{gate}' (total={}, skipped_by_ssot={}) in {}",
        found.gating,
        found.total,
        found.skipped,
        report.display()
    );
    Ok(i32::from(found.gating > 0))
}

/// The rules to scan for: the set one, else those of this system or of one it is like.
fn datastream(config: &Config, root: &Path) -> Option<PathBuf> {
    if !config.datastream.is_empty() {
        return Some(root.join(&config.datastream)).filter(|path| path.is_file());
    }
    let release = ["etc/os-release", "usr/lib/os-release"].map(|path| root.join(path));
    let release = fs::read(release.iter().find(|path| path.is_file())?).ok()?;
    let release = String::from_utf8_lossy(&release);
    // The last line of a name counts for ID, every one for ID_LIKE.
    let values = |name: &'static str| {
        let values = release
            .lines()
            .filter_map(move |line| line.strip_prefix(name));
        values.map(|value| value.trim().trim_matches('"'))
    };
    let likes = values("ID_LIKE=").flat_map(str::split_whitespace);
    let systems = values("ID=").next_back().into_iter().chain(likes);
    systems.filter(|id| safe(id)).find_map(|id| {
        let path = format!("usr/share/xml/scap/ssg/content/ssg-{id}-ds.xml");
        let places = [root.join(&path), Path::new("/").join(&path)];
        places.into_iter().find(|path| path.is_file())
    })
}

fn gate(args: &[String]) -> Outcome<i32> {
    let options = options(args)?;
    let config = config(&options.toml)?;
    if let Some(report) = &options.arf {
        let gate = match &options.severity {
            Some(name) if !name.is_empty() => {
                severity(name).map_err(|e| format!("invalid severity gate: {e}"))?
            }
            _ => config.severity_gate,
        };
        return verdict(Path::new(report), &gate, &config.skips);
    }
    if !config.enabled {
        eprintln!("[oscap-im-gate] [compliance].enabled != true -- BOOT-02 scan inert (exit 0)");
        return Ok(0);
    }
    let missing = |what: String| {
        if !options.allow_missing {
            return Err(what.into());
        }
        eprintln!("[oscap-im-gate] {what} -- offline build: BOOT-02 scan deferred");
        Ok(0)
    };
    let usual = if config.remediate {
        "oscap-im"
    } else {
        "oscap"
    };
    let scanner = options.scanner.as_deref().unwrap_or(usual);
    let Some(program) = which(scanner) else {
        return missing(format!("scanner '{scanner}' unavailable"));
    };
    let root = Path::new(options.root.as_deref().unwrap_or("/"));
    let Some(rules) = datastream(&config, root) else {
        return missing(
            "SCAP datastream unavailable for configured [compliance] profile".to_owned(),
        );
    };
    let reports = match &options.reports {
        Some(folder) => folder.into(),
        None => root.join(config.report_path.trim_start_matches('/')),
    };
    fs::create_dir_all(&reports).map_err(|e| format!("{}: {e}", reports.display()))?;
    let report = reports.join("oscap-arf.xml");
    // Only what this scan writes counts.
    fs::remove_file(&report).ok();
    let scratch = tempfile::tempdir()?;
    let mut scan = Command::new(program);
    if !config.remediate {
        scan.args(["xccdf", "eval"]);
    }
    let profile = if config.skips.is_empty() {
        base_profile(&config.profile)
    } else {
        tailored_profile(&config.profile)
    };
    scan.args(["--profile", &profile]);
    scan.arg("--results-arf").arg(&report);
    scan.arg("--report").arg(reports.join("oscap-report.html"));
    if !config.skips.is_empty() {
        let file = scratch.path().join("tailoring.xml");
        fs::write(&file, tailoring(&config))?;
        scan.arg("--tailoring-file").arg(file);
    }
    if config.fetch_remote {
        scan.arg("--fetch-remote-resources");
    }
    scan.arg(rules);
    // 0: every rule passed, 2: one failed, and the severities decide. Anything else is no answer.
    let ended = scan.status().map_err(|e| format!("{scanner}: {e}"))?;
    if !matches!(ended.code(), Some(0 | 2)) {
        return Err(format!("scanner failed with {ended}: {scan:?}").into());
    }
    if !report.is_file() {
        return Err(format!("scanner produced no ARF at {}", report.display()).into());
    }
    verdict(&report, &config.severity_gate, &config.skips)
}
