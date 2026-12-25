// AI-hint: Asserts every tracked file carrying a ${MIOS_*} placeholder has an extension the Quadlet renderer actually substitutes, so an omitted extension cannot ship a unit systemd will not parse.
// AI-related: usr/share/mios/mios.toml, automation/34-render-quadlets.sh, usr/lib/systemd/system/

use crate::Report;
use std::path::Path;

const CHECK: &str = "render-coverage";
const SSOT: &str = "usr/share/mios/mios.toml";

fn cannot_run(why: impl Into<String>) -> Report {
    Report {
        check: CHECK.to_string(),
        ok: false,
        could_not_run: Some(why.into()),
        summary: String::new(),
        findings: Vec::new(),
    }
}

fn walk(
    dir: &Path,
    depth: usize,
    max: usize,
    out: &mut Vec<std::path::PathBuf>,
) -> std::io::Result<()> {
    if depth >= max {
        return Ok(());
    }
    for e in std::fs::read_dir(dir)? {
        let p = e?.path();
        if p.is_dir() {
            walk(&p, depth + 1, max, out)?;
        } else if p.is_file() {
            out.push(p);
        }
    }
    Ok(())
}

pub fn check(root: &Path) -> Report {
    let Ok(text) = std::fs::read_to_string(root.join(SSOT)) else {
        return cannot_run(format!("{SSOT} could not be read"));
    };
    let Ok(val) = text.parse::<toml::Value>() else {
        return cannot_run(format!("{SSOT} did not parse"));
    };
    let exts: Vec<String> = match val
        .get("build")
        .and_then(|b| b.get("quadlet_render"))
        .and_then(|q| q.get("extensions"))
        .and_then(|v| v.as_array())
    {
        Some(a) if !a.is_empty() => a
            .iter()
            .filter_map(|v| v.as_str())
            .map(str::to_string)
            .collect(),
        // An empty list would make every file below "uncovered", which reads as
        // a flood of findings rather than the configuration error it is.
        _ => {
            return cannot_run(
                "[build.quadlet_render].extensions is absent or empty -- the renderer's \
                 scope is SSOT and this check cannot be decided without it",
            )
        }
    };

    // The renderer's own trees and depth, repo-relative: a second list here
    // drifted from the renderer's (it lacked etc/containers/systemd).
    let qr = val.get("build").and_then(|b| b.get("quadlet_render"));
    let dirs: Vec<String> = qr
        .and_then(|q| q.get("dirs"))
        .and_then(|v| v.as_array())
        .map(|a| {
            a.iter()
                .filter_map(|v| v.as_str())
                .map(|d| d.trim_start_matches('/').to_string())
                .collect()
        })
        .unwrap_or_default();
    let Some(max_depth) = qr
        .and_then(|q| q.get("max_depth"))
        .and_then(|v| v.as_integer())
        .and_then(|n| usize::try_from(n).ok())
    else {
        return cannot_run("[build.quadlet_render].max_depth is absent or not a count");
    };
    let mut files = Vec::new();
    for d in &dirs {
        let p = root.join(d);
        if p.is_dir() {
            if let Err(e) = walk(&p, 0, max_depth, &mut files) {
                return cannot_run(format!("{d} could not be listed: {e}"));
            }
        }
    }
    files.sort();
    if files.is_empty() {
        return cannot_run(
            "the render scan directories hold no files -- an empty scan is not a clean tree",
        );
    }

    let mut findings = Vec::new();
    let mut carrying = 0usize;
    for f in &files {
        let body = match std::fs::read(f) {
            Ok(b) => String::from_utf8_lossy(&b).into_owned(),
            Err(e) => return cannot_run(format!("{} could not be read: {e}", f.display())),
        };
        if !body.contains("${MIOS_") {
            continue;
        }
        carrying += 1;
        let ext = f
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or("")
            .to_string();
        if !exts.iter().any(|e| e == &ext) {
            let rel = f.strip_prefix(root).unwrap_or(f).display();
            findings.push(format!(
                "{rel} carries a ${{MIOS_*}} placeholder but '.{ext}' is not on \
                 [build.quadlet_render].extensions, so the renderer never substitutes it \
                 and the placeholder ships verbatim"
            ));
        }
    }

    let ok = findings.is_empty();
    Report {
        check: CHECK.to_string(),
        ok,
        could_not_run: None,
        summary: format!(
            "{carrying} file(s) carry a ${{MIOS_*}} placeholder across {} scanned, all with \
             an extension the renderer substitutes ({} declared)",
            files.len(),
            exts.len()
        ),
        findings,
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    const REF: &str = "ListenStream=${MIOS_PLANTED}\n";

    #[test]
    fn every_placeholder_in_a_declared_tree_has_a_rendered_extension() {
        let table = |ext: &str, dirs: &str| {
            format!(
                "[build.quadlet_render]\nextensions = [{ext}]\nmax_depth = 2\ndirs = [{dirs}]\n"
            )
        };
        let units = table("\"service\"", "\"/units\"");
        let finding = |rel: &str, ext: &str| {
            format!("{rel} carries a ${{MIOS_*}} placeholder but '.{ext}' is not on [build.quadlet_render].extensions, \
                     so the renderer never substitutes it and the placeholder ships verbatim")
        };
        type Row<'a> = (
            &'a str,
            String,
            &'a [(&'a str, &'a str)],
            Result<Vec<String>, &'a str>,
        );
        let rows: Vec<Row> = vec![
            (
                "a placeholder the renderer never reaches",
                units.clone(),
                &[("units/x.timer", REF)],
                Ok(vec![finding("units/x.timer", "timer")]),
            ),
            (
                "covered once its extension is declared",
                table("\"service\", \"socket\"", "\"/units\""),
                &[("units/x.socket", REF)],
                Ok(vec![]),
            ),
            (
                "named once it is not",
                units.clone(),
                &[("units/x.service", REF), ("units/x.socket", REF)],
                Ok(vec![finding("units/x.socket", "socket")]),
            ),
            (
                "every offender, to the declared depth",
                units.clone(),
                &[
                    ("units/a", REF),
                    ("units/u/b.conf", REF),
                    ("units/u/v/c.conf", REF),
                    ("units/plain.conf", "x\n"),
                ],
                Ok(vec![
                    finding("units/a", ""),
                    finding("units/u/b.conf", "conf"),
                ]),
            ),
            (
                "an undeclared tree is not scanned, so nothing is judged",
                table("\"service\"", "\"/etc/mios\", \"/units/none\""),
                &[("units/x.timer", REF)],
                Err("an empty scan is not a clean tree"),
            ),
            (
                "an unreadable file",
                units.clone(),
                &[("units/x.service", "->/proc/self/mem")],
                Err("x.service could not be read"),
            ),
            (
                "a file that is not UTF-8 text throughout is still judged",
                units.clone(),
                &[("units/x.timer", "latin1:ListenStream=${MIOS_PLANTED}\n")],
                Ok(vec![finding("units/x.timer", "timer")]),
            ),
            (
                "no extensions",
                table("", "\"/units\""),
                &[("units/x.timer", REF)],
                Err("extensions is absent or empty"),
            ),
            (
                "no depth",
                units.replace("max_depth = 2\n", ""),
                &[("units/x.timer", REF)],
                Err("max_depth is absent"),
            ),
            (
                "an SSOT that does not parse",
                "[build\n".into(),
                &[],
                Err("did not parse"),
            ),
            ("no SSOT", String::new(), &[], Err("could not be read")),
        ];
        let mut failed = Vec::new();
        for (name, ssot, files, want) in rows {
            let d = tempfile::tempdir().unwrap();
            for (rel, text) in files.iter().chain(&[(SSOT, ssot.as_str())]) {
                let path = d.path().join(rel);
                std::fs::create_dir_all(path.parent().unwrap()).unwrap();
                if let Some(to) = text.strip_prefix("->") {
                    std::os::unix::fs::symlink(to, path).unwrap();
                } else if let Some(text) = text.strip_prefix("latin1:") {
                    std::fs::write(path, [b"# \xe9\n", text.as_bytes()].concat()).unwrap();
                } else if !text.is_empty() {
                    std::fs::write(path, text).unwrap();
                }
            }
            let r = check(d.path());
            let good = match &want {
                Ok(findings) => {
                    r.could_not_run.is_none()
                        && r.findings == *findings
                        && r.ok == findings.is_empty()
                }
                Err(why) => !r.ok && r.could_not_run.as_ref().is_some_and(|w| w.contains(why)),
            };
            if !good {
                failed.push(format!(
                    "{name}: want {want:?}, got {:?} {:?}",
                    r.could_not_run, r.findings
                ));
            }
        }
        assert!(failed.is_empty(), "\n{}", failed.join("\n"));
    }
}
