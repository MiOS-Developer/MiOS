// AI-hint: [security.rpm] fitness function -- fails when a .repo sets gpgcheck=0 / repo_gpgcheck=0 outside the SSOT allowlist (task_2146).
// Usage: mios-ssot-lint rpm-gpg <repo-dir> [--toml <mios.toml>] [--enforce]
// Exit: 0 clean (or warn-only), 1 violations while enforcing, 2 usage/SSOT error.
use std::fs;
use std::path::Path;

#[derive(Default, Debug)]
pub struct Policy {
    pub require: bool,
    pub enforce: bool,
    pub gpgcheck_allow: Vec<String>,
    pub repo_gpgcheck_allow: Vec<String>,
}

fn strings(v: &str) -> Vec<String> {
    v.split('"')
        .skip(1)
        .step_by(2)
        .map(str::to_string)
        .collect()
}

pub fn parse_policy(toml: &str) -> Option<Policy> {
    let mut p = Policy {
        require: true,
        ..Default::default()
    };
    let (mut inside, mut found) = (false, false);
    for raw in toml.lines() {
        let l = raw.trim();
        if l.starts_with('[') {
            inside = l == "[security.rpm]";
            found |= inside;
            continue;
        }
        if !inside || l.starts_with('#') {
            continue;
        }
        let Some((k, v)) = l.split_once('=') else {
            continue;
        };
        let v = v.split('#').next().unwrap_or("").trim();
        match k.trim() {
            "require_gpgcheck" => p.require = v == "true",
            "enforce" => p.enforce = v == "true",
            "gpgcheck_allow" => p.gpgcheck_allow = strings(v),
            "repo_gpgcheck_allow" => p.repo_gpgcheck_allow = strings(v),
            _ => {}
        }
    }
    found.then_some(p)
}

fn allowed(id: &str, list: &[String]) -> bool {
    list.iter()
        .any(|a| a == id || (a.ends_with('-') && id.starts_with(a.as_str())))
}

/// Violations in one .repo file body, as "section key=0" strings.
pub fn scan(body: &str, p: &Policy) -> Vec<String> {
    let mut out = Vec::new();
    let mut sec = String::new();
    for raw in body.lines() {
        let l = raw.trim();
        if l.starts_with('[') && l.ends_with(']') {
            sec = l[1..l.len() - 1].to_string();
        } else if let Some((k, v)) = l.split_once('=') {
            let (k, v) = (k.trim(), v.trim());
            let list = match k {
                "gpgcheck" => &p.gpgcheck_allow,
                "repo_gpgcheck" => &p.repo_gpgcheck_allow,
                _ => continue,
            };
            if v == "0" && !sec.is_empty() && !allowed(&sec, list) {
                out.push(format!("[{sec}] {k}=0"));
            }
        }
    }
    out
}

pub fn run(args: &[String]) -> i32 {
    let mut dir = None;
    let mut toml = String::from("usr/share/mios/mios.toml");
    let mut force = false;
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--toml" => toml = it.next().cloned().unwrap_or_default(),
            "--enforce" => force = true,
            _ => dir = Some(a.clone()),
        }
    }
    let Some(dir) = dir else {
        eprintln!("usage: mios-ssot-lint rpm-gpg <repo-dir> [--toml F] [--enforce]");
        return 2;
    };
    let Some(p) = fs::read_to_string(&toml)
        .ok()
        .and_then(|t| parse_policy(&t))
    else {
        eprintln!("[rpm-gpg] no [security.rpm] in {toml}");
        return 2;
    };
    if !p.require {
        return 0;
    }
    let mut files: Vec<_> = fs::read_dir(Path::new(&dir))
        .map(|d| d.flatten().map(|e| e.path()).collect())
        .unwrap_or_default();
    files.sort();
    let mut bad = 0;
    let enforce = p.enforce || force;
    for f in files
        .iter()
        .filter(|f| f.extension().is_some_and(|e| e == "repo"))
    {
        let body = fs::read_to_string(f).unwrap_or_default();
        for v in scan(&body, &p) {
            bad += 1;
            println!(
                "{}: rpm-gpg policy violation: {}{}",
                if enforce { "ERROR" } else { "WARN" },
                f.file_name().unwrap_or_default().to_string_lossy(),
                v
            );
        }
    }
    i32::from(bad > 0 && enforce)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn policy_and_scan() {
        let p = parse_policy("[security.rpm]\nenforce = true\ngpgcheck_allow = [\"ok-\"]\n[x]\n")
            .unwrap();
        assert!(p.enforce);
        assert!(scan("[ok-1]\ngpgcheck=0\n", &p).is_empty());
        assert_eq!(scan("[bad]\ngpgcheck=0\n[g]\ngpgcheck=1\n", &p).len(), 1);
    }
}
