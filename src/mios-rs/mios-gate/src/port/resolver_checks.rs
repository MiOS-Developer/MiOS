// AI-hint: Checks that nothing bypasses the shared resolver or client: hardcoded image refs, hand-rolled PowerShell TOML parsers, per-call HTTP clients.
// AI-related: src/mios-rs/mios-gate/src/port/mod.rs, usr/libexec/mios/mios-resolve-latest, installation/mios-common.ps1, usr/share/mios/mios.toml
use super::support::{at, present, ssot, strings, text_lossy, try_walk, under, Check, Ctx, Walk};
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
    let mut findings = Vec::new();
    for path in try_walk(&ctx.root, Walk::default())? {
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
    let mut findings = Vec::new();
    for path in try_walk(&base, Walk::default())? {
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
    use super::super::support::{
        fixture::{verify, Do, Do::*, Row},
        SSOT,
    };
    use super::CHECKS;

    #[test]
    fn a_bypassed_resolver_or_client_is_named() {
        const REL: &str = "usr/libexec/mios/mios-resolve-latest";
        const PARSER: &str = r"$line -match '^\[(.+)\]'";
        const NO_REF: &str = "clean: mios-resolve-latest derives its refs from the SSOT";
        const NO_PARSER: &str = "clean: No ad-hoc regex TOML parsers outside the shared resolver";
        const NO_CLIENT: &str = "clean: no per-call httpx.AsyncClient( above its ceiling";
        const ONE: &str = "c = httpx.AsyncClient()\n  # httpx.AsyncClient(\n";
        const CAPPED: &[Do] = &[
            Write(
                SSOT,
                r#"[drift.adhoc_httpx_clients]
factories = ["usr/lib/mios/agent-pipe/pool.py"]
[drift.adhoc_httpx_clients.ceilings]
"usr/lib/mios/agent-pipe/capped.py" = 1
"#,
            ),
            Write("usr/lib/mios/agent-pipe/pool.py", ONE),
            Write("usr/lib/mios/agent-pipe/capped.py", ONE),
            Write("usr/lib/mios/agent-pipe/test_x.py", ONE),
            Write("usr/lib/mios/agent-pipe/notes.md", ONE),
            Write("usr/lib/mios/agent-pipe/ok.py", "# httpx.AsyncClient(\n"),
        ];
        const PIPE: Do = Write("usr/lib/mios/agent-pipe/a.py", "x");
        const RESOLVER: &str = "resolver-ssot-refs";
        const PARSERS: &str = "adhoc-toml-parsers";
        const CLIENTS: &str = "no-adhoc-httpx-client";
        let rows: &[Row] = &[
            (
                "a quoted image ref, past comments, odd line ends and undecodable bytes",
                RESOLVER,
                &[&[Bytes(REL, b"#!/bin/bash\r\n  # 'docker.io/a/b:1'\rx=\"doc\xffker.io/a/b:1\" 'ghcr.io/c:2'\n    local r=\"docker.io/a/b:pg16\"\n")]],
                &[],
                &["3: \"docker.io/a/b:1\"", "4: \"docker.io/a/b:pg16\""],
            ),
            (
                "variables, untagged names and comments",
                RESOLVER,
                &[&[Write(REL, "x=\"$ref\"\ny='docker.io/a/b'\n# 'docker.io/a/b:1'\n")]],
                &[],
                &[NO_REF],
            ),
            (
                "no resolver in this tree",
                RESOLVER,
                &[],
                &[],
                &["clean: usr/libexec/mios/mios-resolve-latest is not in this tree; skipped"],
            ),
            (
                "the tracked resolver is gone",
                RESOLVER,
                &[&[Write(REL, "")]],
                &[Remove(REL)],
                &["cannot run: usr/libexec/mios/mios-resolve-latest is tracked but missing from the worktree -- the subject of this check is gone, which is not a pass"],
            ),
            (
                "the resolver cannot be read",
                RESOLVER,
                &[],
                &[Write("usr/libexec/mios/mios-resolve-latest/x", "")],
                &["cannot run: usr/libexec/mios/mios-resolve-latest: Is a directory (os error 21)"],
            ),
            (
                "each hand-rolled TOML parser",
                PARSERS,
                &[&[
                    Write("a.ps1", r"$raw -match '(?s)\[ports\](.*)'"),
                    Write("b.ps1", r"$raw -match '(?ms)^\s*\[ports'"),
                    Write("c.ps1", r"$line -match  '^\[(.+)\]'"),
                    Write("installation/mios-common.ps1", PARSER),
                    Write("target/d.ps1", PARSER),
                ]],
                &[Write("tools/untracked.ps1", PARSER)],
                &[
                    "a.ps1 regex-parses mios.toml itself; call Get-MiosSsotValue from installation/mios-common.ps1 instead",
                    "b.ps1 regex-parses mios.toml itself; call Get-MiosSsotValue from installation/mios-common.ps1 instead",
                    "c.ps1 regex-parses mios.toml itself; call Get-MiosSsotValue from installation/mios-common.ps1 instead",
                    "tools/untracked.ps1 regex-parses mios.toml itself; call Get-MiosSsotValue from installation/mios-common.ps1 instead",
                ],
            ),
            (
                "the shared resolver, other files, and skipped directories",
                PARSERS,
                &[&[
                    Write("installation/mios-common.ps1", PARSER),
                    Write("notes.md", PARSER),
                    Write("ok.ps1", "Get-MiosSsotValue 'ports'"),
                ]],
                &[
                    Write("usr/share/mios/vendored/tool/bad.ps1", PARSER),
                    Write(".cargo/registry/src/crate/bad.ps1", PARSER),
                    Write("target/debug/bad.ps1", PARSER),
                    Write(".devloop/scratch/bad.ps1", PARSER),
                    Write("nested/bad.ps1", PARSER),
                    Write("nested/.git/HEAD", ""),
                ],
                &[NO_PARSER],
            ),
            (
                "a script that cannot be read",
                PARSERS,
                &[&[Link("a.ps1", "gone")]],
                &[],
                &["a.ps1 could not be read: No such file or directory (os error 2)"],
            ),
            (
                "clients within their ceilings",
                CLIENTS,
                &[CAPPED],
                &[],
                &[NO_CLIENT],
            ),
            (
                "clients above their ceilings",
                CLIENTS,
                &[CAPPED],
                &[
                    Write("usr/lib/mios/agent-pipe/capped.py", "httpx.AsyncClient(\nhttpx.AsyncClient(\n"),
                    Write("usr/lib/mios/agent-pipe/mios_pipe/routing/new.py", "    async with httpx.AsyncClient(timeout=1) as s:\n"),
                ],
                &[
                    "usr/lib/mios/agent-pipe/capped.py opens 2 ad-hoc httpx.AsyncClient( (ceiling 1); route it through mios_pipe.kernel.outbound.post_json / _get_client()",
                    "usr/lib/mios/agent-pipe/mios_pipe/routing/new.py opens 1 ad-hoc httpx.AsyncClient( (ceiling 0); route it through mios_pipe.kernel.outbound.post_json / _get_client()",
                ],
            ),
            (
                "no ceilings without mios.toml",
                CLIENTS,
                &[&[PIPE]],
                &[],
                &["cannot run: <root>/usr/share/mios/mios.toml: No such file or directory (os error 2)"],
            ),
            (
                "no agent-pipe in this tree",
                CLIENTS,
                &[&[Write(SSOT, "")]],
                &[],
                &["clean: no agent-pipe in this tree; skipped"],
            ),
            (
                "the tracked agent-pipe is gone",
                CLIENTS,
                &[&[Write(SSOT, ""), PIPE]],
                &[Remove("usr/lib/mios/agent-pipe")],
                &["cannot run: usr/lib/mios/agent-pipe is tracked but missing from the worktree -- the subject of this check is gone, which is not a pass"],
            ),
            (
                "an agent-pipe that is not a directory",
                CLIENTS,
                &[&[Write(SSOT, ""), Write("usr/lib/mios/agent-pipe", "")]],
                &[],
                &["cannot run: <root>/usr/lib/mios/agent-pipe: Not a directory (os error 20)"],
            ),
            (
                "a module that cannot be read",
                CLIENTS,
                &[&[Write(SSOT, ""), Link("usr/lib/mios/agent-pipe/a.py", "gone")]],
                &[],
                &["cannot run: usr/lib/mios/agent-pipe/a.py: No such file or directory (os error 2)"],
            ),
            (
                "[drift] is not a table",
                CLIENTS,
                &[&[Write(SSOT, "drift = 3"), PIPE]],
                &[],
                &["cannot run: mios.toml drift is not a table: 3"],
            ),
            (
                "the client policy is not a table",
                CLIENTS,
                &[&[Write(SSOT, "[drift]\nadhoc_httpx_clients = 3"), PIPE]],
                &[],
                &["cannot run: mios.toml drift.adhoc_httpx_clients is not a table: 3"],
            ),
            (
                "the ceilings are not a table",
                CLIENTS,
                &[&[Write(SSOT, "[drift.adhoc_httpx_clients]\nceilings = 3"), PIPE]],
                &[],
                &["cannot run: mios.toml drift.adhoc_httpx_clients.ceilings is not a table: 3"],
            ),
            (
                "the factories are not a list",
                CLIENTS,
                &[&[Write(SSOT, "[drift.adhoc_httpx_clients]\nfactories = 3"), PIPE]],
                &[],
                &["cannot run: mios.toml drift.adhoc_httpx_clients.factories is not a array: 3"],
            ),
            (
                "a ceiling is not a number",
                CLIENTS,
                &[&[Write(SSOT, "[drift.adhoc_httpx_clients.ceilings]\n\"usr/lib/mios/agent-pipe/a.py\" = \"1\""), PIPE]],
                &[],
                &["cannot run: [drift.adhoc_httpx_clients.ceilings].\"usr/lib/mios/agent-pipe/a.py\" is not an integer: \"1\""],
            ),
        ];
        verify(CHECKS, rows);
    }
}
