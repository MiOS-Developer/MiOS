// AI-hint: `miosd compliance-gate`: the BOOT-02 OpenSCAP scan-only build gate in one typed path. Reads [compliance] from mios.toml (DEFAULT OFF: enabled != true is a no-op exit 0), resolves the SSG datastream (explicit [compliance].datastream, else ssg-<os-release ID>-ds.xml from the scap-security-guide RPM), runs the external `oscap xccdf eval`, then counts FAILED rules at/above severity_gate in the ARF (high>medium>low, "any" = every fail). Fail-closed once opted in: exit 1 on gating fails, 2 on a missing oscap/datastream/ARF or an unparseable report. `--arf` runs the verdict alone.
// AI-related: automation/86-oscap-compliance.sh, usr/libexec/mios/mios-oscap-gate, usr/share/mios/mios.toml [compliance]
// AI-doc: usr/share/doc/mios/manual/automation.md

use std::path::{Path, PathBuf};
use std::process::Command;

use clap::Args;
use toml::Value;

#[derive(Args, Debug, Clone)]
pub struct ComplianceGateArgs {
    /// Read [compliance] from this TOML file instead of the layered SSOT
    #[arg(long)]
    pub toml: Option<PathBuf>,
    /// Verdict only: count failed rules in this ARF/XCCDF results file
    #[arg(long)]
    pub arf: Option<PathBuf>,
    /// Severity gate for --arf (default: [compliance].severity_gate, else high)
    #[arg(long)]
    pub severity: Option<String>,
    /// Print the resolved datastream path and stop
    #[arg(long)]
    pub resolve_only: bool,
    #[arg(long, default_value = "oscap")]
    pub oscap: String,
    #[arg(long, default_value = "rpm")]
    pub rpm: String,
    #[arg(long, default_value = "/etc/os-release")]
    pub os_release: PathBuf,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Config {
    pub enabled: bool,
    pub profile: String,
    pub datastream: String,
    pub severity_gate: String,
    pub remediate: bool,
    pub fetch_remote_resources: bool,
    pub report_path: PathBuf,
}

impl Config {
    /// Absent table or key = vendor default (DEFAULT OFF); a wrongly typed `enabled` is not "true".
    pub fn from_ssot(doc: &Value) -> Self {
        let t = doc.get("compliance").and_then(Value::as_table);
        let s = |k: &str, d: &str| {
            t.and_then(|t| t.get(k))
                .and_then(Value::as_str)
                .map(str::trim)
                .unwrap_or(d)
                .to_string()
        };
        let b = |k: &str| t.and_then(|t| t.get(k)).and_then(Value::as_bool) == Some(true);
        Config {
            enabled: b("enabled"),
            profile: s("profile", "standard"),
            datastream: s("datastream", ""),
            severity_gate: normalize_gate(&s("severity_gate", "high")),
            remediate: b("remediate"),
            fetch_remote_resources: b("fetch_remote_resources"),
            report_path: PathBuf::from(s("report_path", "/usr/share/mios/compliance")),
        }
    }
}

fn normalize_gate(g: &str) -> String {
    let g = g.trim().to_lowercase();
    if matches!(g.as_str(), "high" | "medium" | "low" | "any") {
        g
    } else {
        "high".into()
    }
}

fn rank(sev: &str) -> u8 {
    match sev {
        "low" => 1,
        "medium" => 2,
        "high" => 3,
        _ => 0,
    }
}

fn local(name: &str) -> &str {
    name.rsplit(':').next().unwrap_or(name)
}

/// Attributes of a start tag body (after the name), quote-aware.
fn attrs(body: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let b = body.as_bytes();
    let mut i = 0;
    while i < b.len() {
        while i < b.len() && (b[i].is_ascii_whitespace() || b[i] == b'/') {
            i += 1;
        }
        let ks = i;
        while i < b.len() && b[i] != b'=' && !b[i].is_ascii_whitespace() {
            i += 1;
        }
        let key = &body[ks..i];
        while i < b.len() && b[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= b.len() || b[i] != b'=' {
            continue;
        }
        i += 1;
        while i < b.len() && b[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= b.len() || (b[i] != b'"' && b[i] != b'\'') {
            continue;
        }
        let q = b[i];
        i += 1;
        let vs = i;
        while i < b.len() && b[i] != q {
            i += 1;
        }
        out.push((key.to_string(), body[vs..i.min(b.len())].to_string()));
        i += 1;
    }
    out
}

fn attr<'a>(a: &'a [(String, String)], k: &str) -> &'a str {
    a.iter()
        .find(|(n, _)| n == k)
        .map(|(_, v)| v.as_str())
        .unwrap_or("")
}

/// Returns (gating fails, total fails). Namespace-agnostic; Err on malformed XML.
pub fn evaluate(xml: &str, gate: &str) -> Result<(usize, usize), String> {
    let mut rule_sev = std::collections::HashMap::new();
    let mut fails: Vec<(String, String)> = Vec::new();
    let mut stack: Vec<String> = Vec::new();
    let mut cur_rr: Option<(String, String)> = None; // idref, own severity
    let mut in_result = false;
    let mut result_text = String::new();
    let mut seen_root = false;
    let mut rest = xml;
    while let Some(lt) = rest.find('<') {
        let text = &rest[..lt];
        if in_result {
            result_text.push_str(text);
        }
        rest = &rest[lt..];
        let end_of = |pat: &str, from: usize| rest[from..].find(pat).map(|p| p + from + pat.len());
        let adv = if rest.starts_with("<!--") {
            end_of("-->", 4)
        } else if rest.starts_with("<![CDATA[") {
            let e = end_of("]]>", 9);
            if let (true, Some(e)) = (in_result, e) {
                result_text.push_str(&rest[9..e - 3]);
            }
            e
        } else if rest.starts_with("<?") {
            end_of("?>", 2)
        } else if rest.starts_with("<!") {
            end_of(">", 2)
        } else {
            None
        };
        if let Some(e) = adv {
            rest = &rest[e..];
            continue;
        }
        if rest.starts_with("<!") || rest.starts_with("<?") {
            return Err("unterminated markup".into());
        }
        // a tag; find its closing '>' outside quotes
        let mut q = 0u8;
        let mut gt = None;
        for (i, c) in rest.bytes().enumerate().skip(1) {
            match (q, c) {
                (0, b'"') | (0, b'\'') => q = c,
                (x, y) if x != 0 && x == y => q = 0,
                (0, b'>') => {
                    gt = Some(i);
                    break;
                }
                _ => {}
            }
        }
        let gt = gt.ok_or("unterminated tag")?;
        let inner = &rest[1..gt];
        rest = &rest[gt + 1..];
        if let Some(name) = inner.strip_prefix('/') {
            let name = local(name.trim()).to_string();
            match stack.pop() {
                Some(open) if open == name => {}
                _ => return Err(format!("mismatched closing tag </{name}>")),
            }
            if name == "result" && in_result {
                in_result = false;
                if let Some((id, sev)) = &cur_rr {
                    if result_text.trim().eq_ignore_ascii_case("fail") {
                        fails.push((id.clone(), sev.clone()));
                    }
                }
            } else if name == "rule-result" {
                cur_rr = None;
            }
            continue;
        }
        let selfclose = inner.ends_with('/');
        let inner = inner.trim_end_matches('/');
        let (qname, body) = match inner.find(|c: char| c.is_whitespace()) {
            Some(p) => (&inner[..p], &inner[p..]),
            None => (inner, ""),
        };
        let name = local(qname).to_string();
        seen_root = true;
        let a = attrs(body);
        match name.as_str() {
            "Rule" => {
                let id = attr(&a, "id");
                if !id.is_empty() {
                    rule_sev.insert(id.to_string(), attr(&a, "severity").trim().to_lowercase());
                }
            }
            "rule-result" => {
                cur_rr = Some((
                    attr(&a, "idref").to_string(),
                    attr(&a, "severity").trim().to_lowercase(),
                ));
            }
            "result" if cur_rr.is_some() && !selfclose => {
                in_result = true;
                result_text.clear();
            }
            _ => {}
        }
        if selfclose {
            if name == "rule-result" {
                cur_rr = None;
            }
        } else {
            stack.push(name);
        }
    }
    if !seen_root || !stack.is_empty() {
        return Err("not well-formed XML".into());
    }
    let total = fails.len();
    let count = fails
        .iter()
        .filter(|(id, own)| {
            gate == "any" || {
                let sev = if own.is_empty() {
                    rule_sev.get(id).map(String::as_str).unwrap_or("")
                } else {
                    own
                };
                rank(sev) >= rank(gate)
            }
        })
        .count();
    Ok((count, total))
}

fn verdict(arf: &Path, gate: &str) -> i32 {
    match std::fs::read_to_string(arf)
        .map_err(|e| e.to_string())
        .and_then(|x| evaluate(&x, gate))
    {
        Ok((n, total)) => {
            println!("{n}");
            eprintln!(
                "[miosd compliance-gate] {n} failed rule(s) at/above '{gate}' (of {total} total fail(s)) in {}",
                arf.display()
            );
            i32::from(n > 0)
        }
        Err(e) => {
            eprintln!(
                "[miosd compliance-gate] ERROR: cannot parse {}: {e}",
                arf.display()
            );
            2
        }
    }
}

/// Explicit path, else ssg-<os-release ID>-ds.xml out of `rpm -ql scap-security-guide`.
pub fn resolve_datastream(cfg: &Config, a: &ComplianceGateArgs) -> Result<PathBuf, String> {
    let path = if !cfg.datastream.is_empty() {
        PathBuf::from(&cfg.datastream)
    } else {
        let id = std::fs::read_to_string(&a.os_release)
            .ok()
            .and_then(|t| {
                t.lines().find_map(|l| {
                    l.strip_prefix("ID=")
                        .map(|v| v.trim().trim_matches(|c| c == '"' || c == '\'').to_string())
                })
            })
            .unwrap_or_default();
        let want = format!("/ssg-{id}-ds.xml");
        let out = Command::new(&a.rpm)
            .args(["-ql", "scap-security-guide"])
            .output();
        out.ok()
            .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
            .and_then(|s| s.lines().find(|l| l.ends_with(&want)).map(PathBuf::from))
            .unwrap_or_default()
    };
    if !path.as_os_str().is_empty() && path.is_file() {
        Ok(path)
    } else {
        Err("SSG datastream not found. Is scap-security-guide installed".into())
    }
}

fn load_config(a: &ComplianceGateArgs) -> Result<Config, String> {
    let doc = match &a.toml {
        // an unreadable/unparseable file is the vendor-default (off) state, as the shell helper had it
        Some(p) => std::fs::read_to_string(p)
            .ok()
            .and_then(|t| t.parse::<Value>().ok())
            .unwrap_or(Value::Table(Default::default())),
        None => {
            let root = std::env::var_os("MIOS_ROOT")
                .map(PathBuf::from)
                .unwrap_or_else(|| "/".into());
            mios_resolver::resolve_merged(Some(&root), false).map_err(|e| e.to_string())?
        }
    };
    Ok(Config::from_ssot(&doc))
}

/// Returns the process exit code.
pub fn run(a: &ComplianceGateArgs) -> i32 {
    let cfg = match load_config(a) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("[miosd compliance-gate] cannot resolve mios.toml: {e}");
            return 2;
        }
    };
    if let Some(arf) = &a.arf {
        let gate = a
            .severity
            .as_deref()
            .map(normalize_gate)
            .unwrap_or(cfg.severity_gate.clone());
        return verdict(arf, &gate);
    }
    if !cfg.enabled {
        eprintln!("[miosd compliance-gate] [compliance].enabled != true -- scan-only gate disabled (no-op)");
        return 0;
    }
    let ds = match resolve_datastream(&cfg, a) {
        Ok(p) => p,
        Err(e) => {
            eprintln!("[miosd compliance-gate] {e}");
            return 2;
        }
    };
    if a.resolve_only {
        println!("{}", ds.display());
        return 0;
    }
    if cfg.remediate {
        eprintln!("[miosd compliance-gate] [compliance].remediate=true is IGNORED: this is the scan-only gate");
    }
    if let Err(e) = std::fs::create_dir_all(&cfg.report_path) {
        eprintln!(
            "[miosd compliance-gate] cannot create {}: {e}",
            cfg.report_path.display()
        );
        return 2;
    }
    let arf = cfg.report_path.join("oscap-results-arf.xml");
    let html = cfg.report_path.join("oscap-report.html");
    let mut cmd = Command::new(&a.oscap);
    cmd.args(["xccdf", "eval", "--profile"])
        .arg(format!(
            "xccdf_org.ssgproject.content_profile_{}",
            cfg.profile
        ))
        .arg("--results-arf")
        .arg(&arf)
        .arg("--report")
        .arg(&html);
    if cfg.fetch_remote_resources {
        cmd.arg("--fetch-remote-resources");
    }
    cmd.arg(&ds);
    eprintln!(
        "[miosd compliance-gate] Scanning: profile={} severity_gate={} ds={}",
        cfg.profile,
        cfg.severity_gate,
        ds.display()
    );
    // oscap rc 0 = pass, 2 = some rule failed (the verdict below decides); anything else is a tool error.
    match cmd.status() {
        Ok(s) if matches!(s.code(), Some(0) | Some(1) | Some(2)) => {}
        Ok(s) => {
            eprintln!("[miosd compliance-gate] oscap tool error ({s})");
            return 2;
        }
        Err(e) => {
            eprintln!(
                "[miosd compliance-gate] [compliance].enabled=true but cannot run '{}': {e}",
                a.oscap
            );
            return 2;
        }
    }
    if !arf.is_file() {
        eprintln!("[miosd compliance-gate] oscap produced no ARF");
        return 2;
    }
    let rc = verdict(&arf, &cfg.severity_gate);
    match rc {
        0 => eprintln!(
            "[miosd compliance-gate] PASSED: 0 failed rules at/above severity '{}'",
            cfg.severity_gate
        ),
        1 => eprintln!(
            "[miosd compliance-gate] FAILED: failed rules at/above severity '{}'",
            cfg.severity_gate
        ),
        _ => {}
    }
    rc
}

#[cfg(test)]
mod tests {
    use super::*;

    const ARF: &str = r#"<?xml version="1.0"?><arf:asset-report-collection xmlns:arf="x" xmlns:xccdf="y">
<xccdf:Benchmark><xccdf:Rule id="r_hi" severity="high"/><xccdf:Rule id="r_lo" severity="low"/><xccdf:Rule id="r_med" severity="medium"/></xccdf:Benchmark>
<xccdf:TestResult>
<xccdf:rule-result idref="r_hi"><xccdf:result>fail</xccdf:result></xccdf:rule-result>
<xccdf:rule-result idref="r_lo"><xccdf:result>fail</xccdf:result></xccdf:rule-result>
<xccdf:rule-result idref="r_med"><xccdf:result>pass</xccdf:result></xccdf:rule-result>
<xccdf:rule-result idref="r_x" severity="medium"><xccdf:result>fail</xccdf:result></xccdf:rule-result>
</xccdf:TestResult></arf:asset-report-collection>"#;

    #[test]
    fn counts_by_threshold() {
        assert_eq!(evaluate(ARF, "high"), Ok((1, 3)));
        assert_eq!(evaluate(ARF, "medium"), Ok((2, 3)));
        assert_eq!(evaluate(ARF, "low"), Ok((3, 3)));
        assert_eq!(evaluate(ARF, "any"), Ok((3, 3)));
    }

    #[test]
    fn malformed_is_error() {
        assert!(evaluate("<a><b></a>", "high").is_err());
        assert!(evaluate("not xml", "high").is_err());
    }

    #[test]
    fn default_off() {
        let c = Config::from_ssot(&"x = 1".parse::<Value>().unwrap());
        assert!(!c.enabled);
        let c = Config::from_ssot(&"[compliance]\nenabled = \"true\"".parse::<Value>().unwrap());
        assert!(!c.enabled);
    }

    #[test]
    fn the_scan_is_off_unless_asked_for_and_then_every_failure_refuses() {
        let dir = tempfile::tempdir().unwrap();
        let at = |name: &str| dir.path().join(name);
        let put = |name: &str, body: &str| std::fs::write(at(name), body).unwrap();
        let here = dir.path().display();
        // Written by a shell: a test that starts a program meanwhile must not hold them open.
        let script = |name: &str, body: &str| {
            let mut sh = Command::new("sh");
            let make = "printf '#!/bin/sh\n%s\n' \"$1\" > \"$0\" && chmod +x \"$0\"";
            assert!(sh
                .args(["-c", make])
                .arg(at(name))
                .arg(body)
                .status()
                .unwrap()
                .success());
        };
        script(
            "rpm",
            &format!("echo /other/ssg-rhel-ds.xml; echo {here}/ssg-fedora-ds.xml"),
        );
        script(
            "oscap",
            &format!("echo \"$@\" > {here}/args; . {here}/scan"),
        );
        put("os-release", "NAME=x\nID=\"fedora\"\n");
        put("ssg-fedora-ds.xml", "<x/>");
        put("arf", ARF);
        put(
            "low",
            &ARF.replace("\"high\"", "\"low\"")
                .replace("\"medium\"", "\"low\""),
        );
        put("broken", "<a><b></a>");
        let run_with = |settings: &str, change: &dyn Fn(&mut ComplianceGateArgs)| {
            put("mios.toml", settings);
            let mut args = ComplianceGateArgs {
                toml: Some(at("mios.toml")),
                arf: None,
                severity: None,
                resolve_only: false,
                oscap: at("oscap").display().to_string(),
                rpm: at("rpm").display().to_string(),
                os_release: at("os-release"),
            };
            change(&mut args);
            run(&args)
        };

        for off in [
            "",
            "[compliance]\nenabled = false",
            "[compliance]\nenabled = \"true\"",
        ] {
            assert_eq!(run_with(off, &|a| a.oscap = "/no/oscap".into()), 0, "{off}");
        }
        assert!(!at("args").exists(), "nothing was scanned");

        let on = format!("[compliance]\nenabled = true\nreport_path = \"{here}/report\"\n");
        let missing = format!("{on}datastream = \"{here}/missing.xml\"");
        assert_eq!(run_with(&missing, &|_| ()), 2, "no datastream");
        put("other-release", "ID=arch\n");
        assert_eq!(
            run_with(&on, &|a| a.os_release = at("other-release")),
            2,
            "none for this system"
        );
        assert_eq!(
            run_with(&on, &|a| a.oscap = "/no/oscap".into()),
            2,
            "no oscap"
        );
        assert_eq!(run_with(&on, &|a| a.resolve_only = true), 0);
        assert!(!at("args").exists(), "nothing was scanned");
        for (scan, want) in [
            ("exit 0", 2), // no report
            ("cp {}/arf {}/report/oscap-results-arf.xml; exit 2", 1),
            ("cp {}/low {}/report/oscap-results-arf.xml; exit 2", 0),
            ("cp {}/broken {}/report/oscap-results-arf.xml", 2),
            ("cp {}/low {}/report/oscap-results-arf.xml; exit 4", 2),
        ] {
            put("scan", &scan.replace("{}", &here.to_string()));
            assert_eq!(run_with(&on, &|_| ()), want, "{scan}");
        }
        let args = std::fs::read_to_string(at("args")).unwrap();
        assert!(
            args.starts_with("xccdf eval --profile xccdf_org.ssgproject.content_profile_standard ")
        );
        assert!(
            args.trim().ends_with(&format!(" {here}/ssg-fedora-ds.xml")),
            "{args}"
        );

        for (report, severity, want) in [
            ("arf", "high", 1),
            ("low", "medium", 0),
            ("low", "any", 1),
            ("broken", "high", 2),
            ("none", "high", 2),
        ] {
            let verdict = run_with("", &|a| {
                (a.arf, a.severity) = (Some(at(report)), Some(severity.into()))
            });
            assert_eq!(verdict, want, "{report} {severity}");
        }
    }
}
