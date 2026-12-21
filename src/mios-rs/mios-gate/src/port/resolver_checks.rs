// AI-hint: Checks that nothing bypasses the shared resolver or client: hardcoded image refs, hand-rolled PowerShell TOML parsers, per-call HTTP clients.
// AI-related: src/mios-rs/mios-gate/src/port/mod.rs, usr/libexec/mios/mios-resolve-latest, installation/mios-common.ps1, usr/share/mios/mios.toml
use super::support::{at, present, ssot, strings, text_lossy, under, walk, Check, Ctx, Walk};
use regex::Regex;

pub const CHECKS: &[super::Named] = &[
    ("resolver-ssot-refs", |ctx| or_stop(resolver_ssot_refs(ctx))),
    ("adhoc-toml-parsers", |ctx| or_stop(adhoc_toml_parsers(ctx))),
    ("no-adhoc-httpx-client", |ctx| {
        or_stop(no_adhoc_httpx_client(ctx))
    }),
];
pub const TOOLS: &[super::Tool] = &[];

fn or_stop(outcome: Result<Check, String>) -> Check {
    outcome.unwrap_or_else(Check::cannot_run)
}

fn regex(pattern: &str) -> Result<Regex, String> {
    Regex::new(pattern).map_err(|e| e.to_string())
}

/// mios-resolve-latest derives its image refs from the SSOT and quotes none itself.
fn resolver_ssot_refs(ctx: &Ctx) -> Result<Check, String> {
    let rel = "usr/libexec/mios/mios-resolve-latest";
    let path = ctx.root.join(rel);
    if !present(&ctx.root, &path)? {
        return Ok(Check::pass(format!("{rel} is not in this tree; skipped")));
    }
    let image_ref = regex(r#"['"][a-z0-9][a-z0-9.\-]*\.[a-z]{2,}/[^\s'"]+:[^\s'"]+['"]"#)?;
    let bytes = std::fs::read(&path).map_err(|e| format!("{rel}: {e}"))?;
    // Undecodable bytes are dropped, not replaced: a replacement would break up a ref.
    let text: String = bytes.utf8_chunks().map(|c| c.valid()).collect();
    let findings = text
        .replace("\r\n", "\n")
        .split(['\n', '\r'])
        .enumerate()
        .filter(|(_, line)| !line.trim_start().starts_with('#'))
        .filter_map(|(i, line)| Some(format!("{}: {}", i + 1, image_ref.find(line)?.as_str())))
        .collect();
    Ok(Check::of(
        findings,
        "mios-resolve-latest derives its refs from the SSOT",
    ))
}

/// No PowerShell script but the shared resolver picks mios.toml apart with a regex.
fn adhoc_toml_parsers(ctx: &Ctx) -> Result<Check, String> {
    let parser = regex(r"\(\?s\)\s*\\\[|\(\?ms\)\^\\s\*\\\[|-match\s+'\^\\\[\(\.\+\)\\\]'")?;
    std::fs::read_dir(&ctx.root).map_err(|e| format!("{}: {e}", ctx.root.display()))?;
    let mut findings = Vec::new();
    for path in walk(&ctx.root, Walk::default()) {
        let rel = under(&path, &ctx.root);
        if !rel.ends_with(".ps1") || path.ends_with("mios-common.ps1") {
            continue;
        }
        match text_lossy(&path) {
            Ok(src) if parser.is_match(&src) => findings.push(format!(
                "{rel} regex-parses mios.toml itself; call Get-MiosSsotValue from installation/mios-common.ps1 instead"
            )),
            Ok(_) => {}
            Err(e) => findings.push(format!("{rel} could not be read: {e}")),
        }
    }
    Ok(Check::of(
        findings,
        "No ad-hoc regex TOML parsers outside the shared resolver",
    ))
}

/// Outbound calls ride the pooled client; the per-call clients left are capped per file.
fn no_adhoc_httpx_client(ctx: &Ctx) -> Result<Check, String> {
    let doc = ssot(&ctx.root)?;
    for (key, want) in [
        ("drift", "table"),
        ("drift.adhoc_httpx_clients", "table"),
        ("drift.adhoc_httpx_clients.ceilings", "table"),
        ("drift.adhoc_httpx_clients.factories", "array"),
    ] {
        if let Some(v) = at(&doc, key).filter(|v| v.type_str() != want) {
            return Err(format!("mios.toml {key} is not a {want}: {v}"));
        }
    }
    let factories = strings(&doc, "drift.adhoc_httpx_clients.factories");
    let ceilings = at(&doc, "drift.adhoc_httpx_clients.ceilings");
    let client = regex(r"\bhttpx\.AsyncClient\(")?;
    let base = ctx.root.join("usr/lib/mios/agent-pipe");
    if !present(&ctx.root, &base)? {
        return Ok(Check::pass("no agent-pipe in this tree; skipped"));
    }
    std::fs::read_dir(&base).map_err(|e| format!("{}: {e}", base.display()))?;
    let mut findings = Vec::new();
    for path in walk(&base, Walk::default()) {
        let rel = under(&path, &ctx.root);
        let name = rel.rsplit('/').next().unwrap_or(&rel);
        if !name.ends_with(".py") || name.starts_with("test_") || factories.contains(&rel) {
            continue;
        }
        let ceiling = match ceilings.and_then(|c| c.get(&rel)) {
            None => 0,
            Some(v) => v.as_integer().ok_or_else(|| {
                format!("[drift.adhoc_httpx_clients.ceilings].{rel:?} is not an integer: {v}")
            })?,
        };
        let src = text_lossy(&path).map_err(|e| format!("{rel}: {e}"))?;
        let opened = src
            .split(['\n', '\r'])
            .filter(|line| client.is_match(line) && !line.trim_start().starts_with('#'))
            .count();
        if opened as i64 > ceiling {
            findings.push(format!(
                "{rel} opens {opened} ad-hoc httpx.AsyncClient( (ceiling {ceiling}); route it through mios_pipe.kernel.outbound.post_json / _get_client()"
            ));
        }
    }
    Ok(Check::of(
        findings,
        "no per-call httpx.AsyncClient( above its ceiling",
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(check: fn(&Ctx) -> Result<Check, String>, files: &[(&str, &[u8])]) -> Check {
        let tmp = tempfile::tempdir().unwrap();
        for (rel, body) in files {
            let path = tmp.path().join(rel);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, body).unwrap();
        }
        or_stop(check(&Ctx {
            root: tmp.path().to_owned(),
            args: Vec::new(),
        }))
    }

    fn clean(check: &Check) -> bool {
        check.findings.is_empty() && check.cannot_run.is_none()
    }

    #[test]
    fn a_quoted_image_ref_is_found_outside_comments() {
        const REL: &str = "usr/libexec/mios/mios-resolve-latest";
        let body =
            b"#!/bin/bash\r\n  # 'docker.io/a/b:1'\rx=\"doc\xffker.io/a/b:1\" 'ghcr.io/c:2'\n";
        let bad = run(resolver_ssot_refs, &[(REL, body)]);
        assert_eq!(bad.findings, ["3: \"docker.io/a/b:1\""]);
        let good = b"x=\"$ref\"\ny='docker.io/a/b'\n# 'docker.io/a/b:1'\n";
        assert!(clean(&run(resolver_ssot_refs, &[(REL, good)])));
    }

    #[test]
    fn a_powershell_script_parsing_toml_itself_is_found() {
        let says = |rel| {
            format!("{rel} regex-parses mios.toml itself; call Get-MiosSsotValue from installation/mios-common.ps1 instead")
        };
        let files: &[(&str, &[u8])] = &[
            ("a.ps1", br"$raw -match '(?s)\[ports\](.*)'"),
            ("b.ps1", br"$raw -match '(?ms)^\s*\[ports'"),
            ("c.ps1", br"$line -match  '^\[(.+)\]'"),
            ("installation/mios-common.ps1", br"$line -match '^\[(.+)\]'"),
            ("target/d.ps1", br"$line -match '^\[(.+)\]'"),
        ];
        let bad = run(adhoc_toml_parsers, files);
        assert_eq!(bad.findings, ["a.ps1", "b.ps1", "c.ps1"].map(says));
        assert!(clean(&run(adhoc_toml_parsers, &files[3..])));
    }

    #[test]
    fn per_call_clients_are_held_to_their_ceiling() {
        let toml = br#"[drift.adhoc_httpx_clients]
factories = ["usr/lib/mios/agent-pipe/pool.py"]
[drift.adhoc_httpx_clients.ceilings]
"usr/lib/mios/agent-pipe/capped.py" = 1
"#;
        let one = b"c = httpx.AsyncClient()\n  # httpx.AsyncClient(\n";
        let files: &[(&str, &[u8])] = &[
            ("usr/share/mios/mios.toml", toml),
            ("usr/lib/mios/agent-pipe/pool.py", one),
            ("usr/lib/mios/agent-pipe/capped.py", one),
            ("usr/lib/mios/agent-pipe/test_x.py", one),
            ("usr/lib/mios/agent-pipe/sub/new.py", one),
        ];
        let bad = run(no_adhoc_httpx_client, files);
        assert_eq!(bad.findings, ["usr/lib/mios/agent-pipe/sub/new.py opens 1 ad-hoc httpx.AsyncClient( (ceiling 0); route it through mios_pipe.kernel.outbound.post_json / _get_client()"]);
        assert!(clean(&run(no_adhoc_httpx_client, &files[..4])));
        assert!(run(no_adhoc_httpx_client, &files[1..]).cannot_run.is_some());
        let not_a_dir: &[(&str, &[u8])] = &[files[0], ("usr/lib/mios/agent-pipe", b"")];
        assert!(run(no_adhoc_httpx_client, not_a_dir).cannot_run.is_some());
        for wrong in [
            "drift = 3",
            "[drift]\nadhoc_httpx_clients = 3",
            "[drift.adhoc_httpx_clients]\nceilings = 3",
            "[drift.adhoc_httpx_clients]\nfactories = 3",
        ] {
            let quiet: &[(&str, &[u8])] = &[
                ("usr/share/mios/mios.toml", wrong.as_bytes()),
                ("usr/lib/mios/agent-pipe/a.py", b"x"),
            ];
            assert!(run(no_adhoc_httpx_client, quiet).cannot_run.is_some());
        }
    }
}
