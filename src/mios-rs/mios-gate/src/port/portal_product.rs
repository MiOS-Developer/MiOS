// AI-hint: Portal product checks: src/mios-portal and its templates render only from the [desktop.portal.gecko] spec, and no tracked file hardcodes a [colors] palette value.
// AI-related: usr/share/mios/mios.toml, src/mios-portal/surfer.json, automation/98-drift-checks.sh
use super::support::{
    at, repr, repr_str, ssot, strings, text, text_lossy, tracked, under, walk, Check, Ctx, Walk,
    SSOT,
};
use regex::Regex;
use std::collections::BTreeSet;
use std::io::ErrorKind;
use std::ops::RangeInclusive;
use std::path::Path;
use toml::{Table, Value};

pub const CHECKS: &[super::Named] = &[
    ("portal-product", |ctx: &Ctx| {
        portal_product(&ctx.root).unwrap_or_else(Check::cannot_run)
    }),
    ("hex-literal-leak", |ctx: &Ctx| {
        hex_literal_leak(&ctx.root).unwrap_or_else(Check::cannot_run)
    }),
];
pub const TOOLS: &[super::Tool] = &[];

const TREE: &str = "src/mios-portal";
const TEMPLATES: &str = "usr/share/mios/theme/templates";
/// Surfer's own theme include patches and the empty Linux include, kept as they are.
const VERBATIM: [&str; 5] = [
    "src/mios-portal/src/browser/themes/shared/browser-shared-css.patch",
    "src/mios-portal/src/browser/themes/shared/jar-inc-mn.patch",
    "src/mios-portal/src/browser/themes/linux/browser-css.patch",
    "src/mios-portal/src/browser/themes/linux/jar-mn.patch",
    "src/mios-portal/src/browser/themes/custom/linux/linux.inc.css",
];

/// `pattern` with Python's `\w` and `\s`. Rust's `\b` still counts marks and joiners as word
/// characters, so the patterns here spell a word's end as `(?:[^\w]|$)`.
fn rx(pattern: &str) -> Result<Regex, String> {
    let pattern = pattern
        .replace(r"\w", r"[\p{L}\p{N}_]")
        .replace(r"\s", r"[\s\x1c-\x1f]");
    Regex::new(&pattern).map_err(|e| e.to_string())
}

/// The colours in `line`: `#` and that many hex digits, not running on into a longer word.
fn colours(line: &str, digits: RangeInclusive<usize>) -> impl Iterator<Item = &str> {
    line.match_indices('#').filter_map(move |(at, _)| {
        let rest = &line[at + 1..];
        let after = rest.trim_start_matches(|c: char| c.is_ascii_hexdigit());
        let len = rest.len() - after.len();
        let runs_on = after.starts_with(|c: char| c.is_alphanumeric() || c == '_');
        (digits.contains(&len) && !runs_on).then(|| &line[at..=at + len])
    })
}

/// The first match in `line`: its capture group when the pattern has one, else all of it.
fn hit<'a>(rx: &Regex, line: &'a str) -> Option<&'a str> {
    let found = rx.captures(line)?;
    let group = found.iter().skip(1).flatten().next().or(found.get(0));
    group.map(|m| m.as_str())
}

/// Line ends as Python's text mode reads them.
fn newlines(text: String) -> String {
    text.replace("\r\n", "\n").replace('\r', "\n")
}

/// Numbered lines, broken where Python's `str.splitlines` breaks them.
fn lines(text: &str) -> impl Iterator<Item = (usize, &str)> {
    let breaks = [
        '\n', '\x0b', '\x0c', '\x1c', '\x1d', '\x1e', '\u{85}', '\u{2028}', '\u{2029}',
    ];
    (1..).zip(text.split(breaks))
}

/// `str(value)`, or `absent`.
fn shown(value: Option<&Value>, absent: &str) -> String {
    match value {
        None => absent.to_owned(),
        Some(Value::String(s)) => s.clone(),
        Some(other) => repr(other),
    }
}

fn repr_or_none(value: Option<&Value>) -> String {
    value.map_or("None".to_owned(), repr)
}

/// The `[colors]` values that are `#` and that many hex digits, in lower case.
fn palette(ssot: &Value, digits: RangeInclusive<usize>) -> BTreeSet<String> {
    let colors = at(ssot, "colors").and_then(Value::as_table);
    let values = colors.into_iter().flatten().filter_map(|(_, v)| v.as_str());
    values
        .filter(|v| {
            v.strip_prefix('#').is_some_and(|hex| {
                digits.contains(&hex.len()) && hex.bytes().all(|b| b.is_ascii_hexdigit())
            })
        })
        .map(str::to_lowercase)
        .collect()
}

/// The files the gate compares with their rendering: the targets of `[dotfiles.registry]`, and the
/// outputs `[laws.projection_registry]` names with a check. An output described in words is only
/// part of a file, so it matches none.
fn rendered(ssot: &Value) -> BTreeSet<&str> {
    let registry = at(ssot, "dotfiles.registry").and_then(Value::as_table);
    let targets = registry.into_iter().flatten().map(|(_, entry)| entry);
    let surfaces = at(ssot, "laws.projection_registry.surfaces").and_then(Value::as_array);
    let checked = |s: &&Value| at(s, "check").and_then(Value::as_str) > Some("");
    let outputs = surfaces.into_iter().flatten().filter(checked);
    targets
        .filter_map(|entry| at(entry, "target")?.as_str())
        .chain(
            outputs
                .filter_map(|s| at(s, "output")?.as_str())
                .flat_map(|o| o.split(", ")),
        )
        .collect()
}

fn hex_literal_leak(root: &Path) -> Result<Check, String> {
    let ssot = ssot(root).map_err(|e| format!("cannot read the SSOT: {e}"))?;
    let palette = palette(&ssot, 6..=6);
    if palette.is_empty() {
        let why = "[colors] declares no #RRGGBB palette".to_owned();
        return Ok(Check::of(vec![why], ""));
    }
    let mut allow = Vec::new();
    if let Some(exempt) = at(&ssot, "security.hex_literal_allowlist.exempt_files") {
        let bad = "[security.hex_literal_allowlist].exempt_files is not a list of regexes";
        for pattern in exempt.as_array().ok_or(bad)? {
            allow.push(rx(pattern.as_str().ok_or(bad)?)?);
        }
    }
    if !root.join(".git").exists() {
        return Ok(Check::pass(
            "skipped: not a git checkout, so there is no tracked file to scan",
        ));
    }
    let files = tracked(root, &[])?;
    let rendered = rendered(&ssot);
    let mut viol = Vec::new();
    for rel in &files {
        if rendered.contains(rel.as_str())
            || rel.starts_with("usr/share/mios/theme/templates/")
            || rel.starts_with("usr/share/mios/theme/fixtures/")
            || allow.iter().any(|a| a.is_match(rel))
        {
            continue;
        }
        let raw = match std::fs::read(root.join(rel)) {
            Ok(raw) => raw,
            // Deleted from the worktree, a dangling link or a submodule: no content to scan.
            Err(e)
                if matches!(
                    e.kind(),
                    ErrorKind::NotFound | ErrorKind::IsADirectory | ErrorKind::NotADirectory
                ) =>
            {
                continue
            }
            Err(e) => return Err(format!("{rel}: {e}")),
        };
        if raw.iter().take(4096).any(|b| *b == 0) {
            continue;
        }
        for (n, line) in lines(&newlines(String::from_utf8_lossy(&raw).into_owned())) {
            for colour in colours(line, 6..=6) {
                if palette.contains(&colour.to_lowercase()) {
                    viol.push(format!(
                        "Violation: {rel}:{n}: hardcoded palette colour {colour} -- render it from [colors] \
                         via a theme template, or list the file in [security.hex_literal_allowlist]"
                    ));
                }
            }
        }
    }
    Ok(Check::of(
        viol,
        format!(
            "no palette hex outside templates, fixtures, checked renderings and the allowlist ({} tracked files)",
            files.len()
        ),
    ))
}

fn portal_product(root: &Path) -> Result<Check, String> {
    if !root.join(SSOT).is_file() {
        return Err(format!("{SSOT} is missing, so nothing was checked"));
    }
    let ssot = ssot(root)?;
    let table = |path: &str| at(&ssot, path).and_then(Value::as_table);
    let (Some(gecko), Some(builder)) = (
        table("desktop.portal.gecko"),
        table("desktop.portal.builder"),
    ) else {
        let why = "[desktop.portal.gecko] or [desktop.portal.builder] is missing";
        return Ok(Check::of(vec![why.to_owned()], ""));
    };
    let mut viol = Vec::new();
    let pins = Pins::new()?;
    pins.walk(gecko, "desktop.portal.gecko", &mut viol);
    pins.walk(builder, "desktop.portal.builder", &mut viol);
    spec(root, gecko, &mut viol);
    linkage(&ssot, gecko, &mut viol);
    let literals = Literals::new()?;
    let targets = registry(root, &ssot, &literals, &mut viol)?;
    mozconfigs(root, &mut viol)?;
    product_tree(root, &targets, &palette(&ssot, 3..=8), &literals, &mut viol)?;
    phase(root, &ssot, gecko, &mut viol)?;
    Ok(Check::of(
        viol,
        format!(
            "[desktop.portal.gecko] spec, {} rendered + {} verbatim product file(s), \
             linkage exception and phase header verified",
            targets.len(),
            VERBATIM.len()
        ),
    ))
}

/// The spec names upstreams, never a version, port or colour of its own.
struct Pins {
    version: Regex,
    port: Regex,
}

impl Pins {
    fn new() -> Result<Pins, String> {
        Ok(Pins {
            version: rx(r"^\s*v?\d+(\.\d+)+(esr|[ab]\d+)?\s*$")?,
            port: rx(r"://[^/\s]*:\d+")?,
        })
    }

    fn walk(&self, table: &Table, at: &str, viol: &mut Vec<String>) {
        for (k, value) in table {
            if let Value::Table(sub) = value {
                self.walk(sub, &format!("{at}.{k}"), viol);
            }
            let Value::String(v) = value else { continue };
            let shown = repr_str(v);
            if self.version.is_match(v) {
                viol.push(format!(
                    "[{at}].{k} = {shown} pins a version; the build resolves it"
                ));
            }
            if k.contains("version") && v != "latest" {
                viol.push(format!(
                    "[{at}].{k} is a version key; MiOS-Portal versions are resolved, not declared"
                ));
            }
            if self.port.is_match(v) {
                viol.push(format!(
                    "[{at}].{k} = {shown} carries a port literal; use ${{MIOS_PORTS_*}}"
                ));
            }
            if colours(v, 3..=8).next().is_some() {
                viol.push(format!(
                    "[{at}].{k} = {shown} carries a colour literal; colours come from [colors]"
                ));
            }
        }
    }
}

fn spec(root: &Path, gecko: &Table, viol: &mut Vec<String>) {
    for k in [
        "name",
        "vendor",
        "app_id",
        "binary",
        "brand",
        "profile_name",
        "profile_root",
        "install_dir",
        "icon_source",
        "license",
        "source_repo",
        "phase_script",
        "home_url",
        "newtab_url",
        "chat_url",
    ] {
        if gecko
            .get(k)
            .and_then(Value::as_str)
            .is_none_or(str::is_empty)
        {
            viol.push(format!("[desktop.portal.gecko].{k} is missing"));
        }
    }
    for sub in ["layout", "policies", "ai"] {
        if !gecko.get(sub).is_some_and(Value::is_table) {
            viol.push(format!("[desktop.portal.gecko.{sub}] is missing"));
        }
    }
    let profile = format!("~/.{}", shown(gecko.get("profile_name"), "None"));
    if gecko.get("profile_root").and_then(Value::as_str) != Some(&profile) {
        viol.push("[desktop.portal.gecko].profile_root must be ~/.<profile_name> (where runtime --profile puts it)".into());
    }
    let icon = gecko.get("icon_source");
    if !root.join(shown(icon, "")).is_file() {
        viol.push(format!(
            "[desktop.portal.gecko].icon_source {} does not exist",
            repr_or_none(icon)
        ));
    }
    let windows = |k| gecko.get("windows").and_then(|w| w.get(k));
    if !windows("mica").is_some_and(Value::is_bool) {
        viol.push(
            "[desktop.portal.gecko.windows].mica must be true or false (widget.windows.mica)"
                .into(),
        );
    }
    if !windows("backdrop")
        .and_then(Value::as_integer)
        .is_some_and(|b| (0..=3).contains(&b))
    {
        viol.push("[desktop.portal.gecko.windows].backdrop must be 0..3 (widget.windows.mica.toplevel-backdrop)".into());
    }
}

/// The Gecko install tree is an explicit, scoped exception to static linkage.
fn linkage(ssot: &Value, gecko: &Table, viol: &mut Vec<String>) {
    let install_dir = shown(gecko.get("install_dir"), "");
    let scope = install_dir.trim_start_matches('/');
    let scope_repr = repr_str(scope);
    if !strings(ssot, "build.native.linux.audit_scopes")
        .iter()
        .any(|s| s == scope)
    {
        viol.push(format!(
            "[build.native.linux].audit_scopes does not audit {scope_repr}"
        ));
    }
    let exceptions: Vec<_> = at(ssot, "build.native.linux.exceptions")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter(|e| e.get("scope").and_then(Value::as_str) == Some(scope))
        .collect();
    if exceptions.is_empty() {
        viol.push(format!(
            "no [[build.native.linux.exceptions]] is scoped to {scope_repr}"
        ));
        return;
    }
    let mut names = Vec::new();
    for e in exceptions {
        let listed = |b: &Value| b.as_array().is_some_and(|b| b.iter().all(Value::is_str));
        if !e.get("binaries").is_none_or(listed) {
            viol.push(format!(
                "the {scope_repr} linkage exception's binaries is not a list of names"
            ));
        }
        names.extend(strings(e, "binaries"));
        names.extend(e.get("binary").and_then(Value::as_str).map(str::to_owned));
        if shown(e.get("reason"), "").trim().is_empty() {
            viol.push(format!("the {scope_repr} linkage exception has no reason"));
        }
    }
    let helpers = ["libxul.so", "plugin-container"].map(Value::from);
    for binary in std::iter::once(gecko.get("binary")).chain(helpers.iter().map(Some)) {
        let name = binary.and_then(Value::as_str);
        if !names.iter().any(|n| Some(n.as_str()) == name) {
            viol.push(format!(
                "the {scope_repr} linkage exception does not name {}",
                repr_or_none(binary)
            ));
        }
    }
}

/// The product files the registry renders; the templates they come from are checked on the way.
fn registry(
    root: &Path,
    ssot: &Value,
    literals: &Literals,
    viol: &mut Vec<String>,
) -> Result<BTreeSet<String>, String> {
    let registry = at(ssot, "dotfiles.registry").and_then(Value::as_table);
    let (mut targets, mut templates) = (BTreeSet::new(), Vec::new());
    for (name, entry) in registry.into_iter().flatten() {
        let target = entry.get("target").and_then(Value::as_str).unwrap_or("");
        if !target.starts_with(&format!("{TREE}/")) {
            continue;
        }
        targets.insert(target.to_owned());
        templates.push(shown(entry.get("template"), ""));
        if !name.starts_with("portal-") {
            viol.push(format!(
                "[dotfiles.registry.{name}] renders into {TREE}/ but is not named portal-*"
            ));
        }
    }
    for name in [
        "portal-surfer",
        "portal-chrome",
        "portal-policies",
        "portal-prefs",
        "portal-mozconfig-common",
        "portal-mozconfig-linux",
        "portal-mozconfig-windows",
        "portal-branding-prefs",
    ] {
        if !registry.is_some_and(|r| r.contains_key(name)) {
            viol.push(format!("[dotfiles.registry.{name}] is missing"));
        }
    }
    for template in templates {
        let path = root.join(&template);
        if !path.is_file() {
            viol.push(format!("portal template {template} is missing"));
            continue;
        }
        let body = newlines(text(&path)?);
        literals.scan(&template, &body, viol);
        if template.ends_with("portal-surfer.json.tmpl") {
            for key in ["version", "displayVersion"] {
                let field = format!("\"{key}\": \"@BUILD:firefox_version@\"");
                if !body.contains(&field) {
                    viol.push(format!(
                        "{template}: {field} is gone -- surfer.json versions are filled at build time only"
                    ));
                }
            }
        }
    }
    Ok(targets)
}

/// The full lane applies the OS mozconfig's mios_portal_compile_options, and only the Linux one may
/// name a linker: configure has no --enable-linker on Windows, nor in an artifact build.
fn mozconfigs(root: &Path, viol: &mut Vec<String>) -> Result<(), String> {
    for (name, is_os, may_link) in [
        ("portal-lane-full.mozconfig.tmpl", false, false),
        ("portal-lane-artifact.mozconfig.tmpl", false, false),
        ("portal-mozconfig-common.tmpl", false, false),
        ("portal-mozconfig-windows.tmpl", true, false),
        ("portal-mozconfig-linux.tmpl", true, true),
    ] {
        let path = root.join(TEMPLATES).join(name);
        if !path.is_file() {
            continue;
        }
        let body = newlines(text(&path)?);
        let set: Vec<_> = lines(&body)
            .map(|(_, line)| line)
            .filter(|line| !line.trim_start().starts_with('#'))
            .collect();
        if !may_link && set.iter().any(|line| line.contains("--enable-linker")) {
            viol.push(format!("{TEMPLATES}/{name}: --enable-linker belongs to the Linux mozconfig's mios_portal_compile_options only"));
        }
        if is_os
            && !set
                .iter()
                .any(|line| line.starts_with("mios_portal_compile_options="))
        {
            viol.push(format!("{TEMPLATES}/{name}: sets no mios_portal_compile_options (the full lane applies it)"));
        }
    }
    Ok(())
}

/// What a product file or template may not spell out, and the hosts it may not name.
struct Literals {
    kinds: [(&'static str, Regex); 4],
    url: Regex,
    cloud_host: Regex,
    ai_host: Regex,
}

impl Literals {
    fn new() -> Result<Literals, String> {
        Ok(Literals {
            kinds: [
                (
                    "version",
                    rx(r"(?:^|[^\w.])(1\d\d\.\d+(?:\.\d+)?(?:esr|[ab]\d+)?)(?:[^\w.]|$)")?,
                ),
                ("version", rx(r"(?:^|[^\w.])(\d+\.\d+\.\d+)(?:[^\w.]|$)")?),
                (
                    "colour",
                    rx(r"(#[0-9A-Fa-f]{3,8})(?:[^\w]|$)|(?:^|[^\w])((?:rgba?|hsla?)\(\s*\d)")?,
                ),
                ("port", rx(r#"localhost:\d|://[^/\s'"]*:\d+"#)?),
            ],
            url: rx(r#"(?i)(?:https?|wss?)://[^\s'"<>)]*"#)?,
            cloud_host: rx(
                r"(?i)(mozilla\.(?:org|com|net|ai)|firefox\.com|mozgcp\.net)(/MPL/2\.0)?",
            )?,
            ai_host: rx(concat!(
                r#"(?i)((?:https?|wss?)://[^\s'"<>)]*(?:fastly-mlpa\.net|mlpa\.fastly\.net|model-hub\.[^\s'"/]+"#,
                r#"|smartwindow\.[^\s'"/]+|mozilla\.ai|mozilla-ai\.[^\s'"/]+)[^\s'"<>)]*)"#,
                r"|(?:^|[^\w.])((?:[a-z0-9-]+\.)*(?:fastly-mlpa\.net|mlpa\.fastly\.net|mozilla\.ai",
                r"|(?:model-hub|smartwindow|mozilla-ai)\.(?:[a-z0-9-]+\.)*(?:org|com|net|ai|io|dev|cloud)))(?:[^\w]|$)",
            ))?,
        })
    }

    fn hosts(&self, rel: &str, body: &str, viol: &mut Vec<String>) {
        for (n, line) in lines(body) {
            // Up to the last such host in the URL that is not the MPL licence's address.
            let cloud = self.url.find_iter(line).find_map(|url| {
                let hosts = self.cloud_host.captures_iter(url.as_str());
                let host = hosts.filter(|c| c.get(2).is_none()).last()?.get(0)?;
                url.as_str().get(..host.end())
            });
            if let Some(host) = cloud {
                viol.push(format!("{rel}:{n}: Mozilla cloud/telemetry host {} is forbidden in MiOS-Portal (Law 5)", repr_str(host)));
            } else if let Some(host) = hit(&self.ai_host, line) {
                viol.push(format!(
                    "{rel}:{n}: Mozilla AI host {} is forbidden in MiOS-Portal (Law 5)",
                    repr_str(host)
                ));
            }
        }
    }

    fn scan(&self, rel: &str, body: &str, viol: &mut Vec<String>) {
        self.hosts(rel, body, viol);
        for (n, line) in lines(body) {
            for (what, rx) in &self.kinds {
                if let Some(found) = hit(rx, line) {
                    viol.push(format!(
                        "{rel}:{n}: literal {what} {} -- it must come from the SSOT",
                        repr_str(found)
                    ));
                }
            }
        }
    }
}

/// Every product file is a rendered target or a verbatim resource, and all of them are there.
fn product_tree(
    root: &Path,
    targets: &BTreeSet<String>,
    palette: &BTreeSet<String>,
    literals: &Literals,
    viol: &mut Vec<String>,
) -> Result<(), String> {
    let tree = root.join(TREE);
    if !tree.is_dir() {
        viol.push(format!(
            "{TREE}/ is missing -- render it (mios-dotfiles-render render portal-...)"
        ));
        return Ok(());
    }
    let mut seen = BTreeSet::new();
    for path in walk(&tree, Walk::default()) {
        let rel = under(&path, root);
        seen.insert(rel.clone());
        let known_type = [
            ".patch",
            ".js",
            ".css",
            ".ftl",
            ".json",
            ".cfg",
            ".mozconfig",
            "/mozconfig",
        ];
        if !known_type.iter().any(|ext| rel.ends_with(ext)) {
            viol.push(format!(
                "{rel}: not a product-tree file type (patch/js/css/ftl/json/cfg/mozconfig only)"
            ));
            continue;
        }
        let verbatim = VERBATIM.contains(&rel.as_str());
        if !verbatim && !targets.contains(&rel) {
            viol.push(format!("{rel}: neither rendered by [dotfiles.registry.portal-*] nor a verbatim Surfer resource"));
        }
        let body = newlines(text_lossy(&path).map_err(|e| format!("{rel}: {e}"))?);
        if verbatim {
            literals.scan(&rel, &body, viol);
        } else {
            literals.hosts(&rel, &body, viol);
            for (n, line) in lines(&body) {
                for colour in colours(line, 3..=8) {
                    if !palette.contains(&colour.to_lowercase()) {
                        viol.push(format!("{rel}:{n}: literal colour {} is not in [colors] SSOT palette (hex-leak task_2036)", repr_str(colour)));
                    }
                }
            }
        }
        if body.contains("@MIOS:") {
            viol.push(format!("{rel}: carries an unrendered @MIOS: token"));
        }
        // Surfer copies these into engine/, where its licence check wants the MPL header.
        let engine = rel.starts_with(&format!("{TREE}/src/"))
            && (rel.ends_with(".js") || rel.ends_with(".css"));
        let head: String = body.chars().take(400).collect();
        if engine
            && !head.contains("This Source Code Form is subject to the terms of the Mozilla Public")
        {
            viol.push(format!("{rel}: no MPL-2.0 header (surfer license-check)"));
        }
    }
    let mut wanted: BTreeSet<&str> = targets.iter().map(String::as_str).collect();
    wanted.extend(VERBATIM);
    for rel in wanted {
        if !seen.contains(rel) {
            viol.push(format!("{rel}: missing from the product tree"));
        }
    }
    Ok(())
}

/// The image phase agrees with [build.phases], and never fetches or compiles Gecko.
fn phase(root: &Path, ssot: &Value, gecko: &Table, viol: &mut Vec<String>) -> Result<(), String> {
    let script = shown(gecko.get("phase_script"), "");
    let phases = at(ssot, "build.phases.list").and_then(Value::as_array);
    let Some(entry) = phases
        .into_iter()
        .flatten()
        .find(|p| p.get("script").and_then(Value::as_str) == Some(&script))
    else {
        viol.push(format!(
            "[build.phases] has no phase for {}",
            repr_str(&script)
        ));
        return Ok(());
    };
    let path = root.join("automation").join(&script);
    if !path.is_file() {
        viol.push(format!("automation/{script} is missing"));
        return Ok(());
    }
    let body = newlines(text(&path)?);
    let header = rx(r"(?m)^# MIOS_APPLY_CLASS=([^\s]+)")?;
    let class = hit(&header, &body);
    let wanted = entry.get("apply_class");
    if class.is_none() || class != wanted.and_then(Value::as_str) {
        viol.push(format!(
            "automation/{script}: MIOS_APPLY_CLASS={} but [build.phases] says {}",
            class.unwrap_or("None"),
            repr_or_none(wanted)
        ));
    }
    for (pattern, why) in [
        (r"MIOS_SURFER_", "a MIOS_SURFER_* default"),
        (
            r"npx surfer|npm (run|install)|mach build|surfer (download|build)",
            "an in-image Gecko fetch or compile (Law 12)",
        ),
        (r":=#|#[0-9A-Fa-f]{6}(?:[^\w]|$)", "a colour fallback"),
        (r"(?:^|[^\w.])1\d\d\.\d+(?:[^\w.]|$)", "a version fallback"),
    ] {
        let banned = rx(pattern)?;
        for (n, line) in lines(&body) {
            if !line.trim_start().starts_with('#') && banned.is_match(line) {
                viol.push(format!("automation/{script}:{n}: {why}"));
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::super::data_safety::planted::{verify, Do::*, Row};
    use super::*;

    const TEMPLATE: &str = "t/portal-surfer.json.tmpl";
    const RENDERED: &str = "src/mios-portal/surfer.json";
    const PHASE: &str = "automation/67-p.sh";
    const SURFER: &str =
        r#"{"version": "@BUILD:firefox_version@", "displayVersion": "@BUILD:firefox_version@"}"#;
    const LICENSED: &str = "/* This Source Code Form is subject to the terms of the Mozilla Public License: https://mozilla.org/MPL/2.0/ */\n";
    const TREE: [(&str, &str); 15] = [
        (
            SSOT,
            r##"
[colors]
bg = "#102030"
[security.hex_literal_allowlist]
exempt_files = ['mios\.toml$', '^old/a\.css$']
[desktop.portal.builder]
lane = "full"
[desktop.portal.gecko]
name = "P"
vendor = "M"
app_id = "a"
binary = "mios-portal"
brand = "mios"
profile_name = "mp"
profile_root = "~/.mp"
install_dir = "/usr/lib/mios/portal"
icon_source = "icon.png"
license = "MPL-2.0"
source_repo = "${R}"
phase_script = "67-p.sh"
home_url = "http://localhost:${P}/"
newtab_url = "http://localhost:${P}/"
chat_url = "${C}"
layout = {}
policies = {}
ai = {}
windows = { mica = true, backdrop = 2 }
[build.native.linux]
audit_scopes = ["usr/lib/mios/portal"]
[[build.native.linux.exceptions]]
scope = "usr/lib/mios/portal"
reason = "upstream"
binaries = ["mios-portal", "libxul.so", "plugin-container"]
[build.phases]
list = [{ script = "67-p.sh", apply_class = "universal" }]
[dotfiles.registry]
portal-surfer = { target = "src/mios-portal/surfer.json", template = "t/portal-surfer.json.tmpl" }
portal-chrome = {}
portal-policies = {}
portal-prefs = {}
portal-mozconfig-common = {}
portal-mozconfig-linux = {}
portal-mozconfig-windows = {}
portal-branding-prefs = {}
"##,
        ),
        ("icon.png", ""),
        (TEMPLATE, SURFER),
        (RENDERED, SURFER),
        (PHASE, "# MIOS_APPLY_CLASS=universal\n"),
        (VERBATIM[0], LICENSED),
        (VERBATIM[1], LICENSED),
        (VERBATIM[2], LICENSED),
        (VERBATIM[3], LICENSED),
        (VERBATIM[4], LICENSED),
        ("old/a.css", "#102030"),
        ("usr/share/mios/theme/templates/a.tmpl", "#102030"),
        ("usr/share/mios/theme/fixtures/a.json", "#102030"),
        ("bin", "\0#102030"),
        ("tool", "#123456 #1020301 #abc\n"),
    ];

    #[test]
    fn each_planted_fault_is_named_exactly() {
        const PORTAL: &str = "portal-product";
        const LEAK: &str = "hex-literal-leak";
        const PORTAL_OK: &[&str] = &["clean: [desktop.portal.gecko] spec, 1 rendered + 5 verbatim product file(s), linkage exception and phase header verified"];
        const LEAK_OK: &[&str] = &["clean: no palette hex outside templates, fixtures, checked renderings and the allowlist (15 tracked files)"];
        const NO_SPEC: &[&str] = &["[desktop.portal.gecko] or [desktop.portal.builder] is missing"];
        const BACKDROP: &[&str] = &["[desktop.portal.gecko.windows].backdrop must be 0..3 (widget.windows.mica.toplevel-backdrop)"];
        const NOT_REGEXES: &[&str] = &[
            "cannot run: [security.hex_literal_allowlist].exempt_files is not a list of regexes",
        ];
        const RENDERS: &str = r#"
[laws.projection_registry]
surfaces = [
  { generator = "g", check = "check_g", output = "rendered/b, rendered/c" },
  { generator = "g", check = "check_g", output = "rendered/part (its data block)" },
  { generator = "g", output = "rendered/unchecked" },
]
[dotfiles.registry]
a = { target = "rendered/a", template = "a.tmpl" }"#;
        const EXEMPT: &str = r"['mios\.toml$', '^old/a\.css$']";

        const ROWS: &[Row] = &[
            ("a tree rendered from its spec", PORTAL, &[], PORTAL_OK),
            (
                "versions pinned in the spec",
                PORTAL,
                &[
                    Swap(SSOT, "lane = \"full\"", "lane = \"158.0\""),
                    Swap(SSOT, "layout = {}", "layout = {}\nfirefox = \"158.0esr\"\nfirefox_version = \"new\"\nsurfer_version = \"latest\""),
                ],
                &[
                    "[desktop.portal.gecko].firefox = '158.0esr' pins a version; the build resolves it",
                    "[desktop.portal.gecko].firefox_version is a version key; MiOS-Portal versions are resolved, not declared",
                    "[desktop.portal.builder].lane = '158.0' pins a version; the build resolves it",
                ],
            ),
            (
                "a port and a colour in the spec, in a table of it too",
                PORTAL,
                &[
                    Swap(SSOT, "chat_url = \"${C}\"", "chat_url = \"http://localhost:80\""),
                    Swap(SSOT, "layout = {}", "layout = {tint = \"#fff\"}"),
                ],
                &[
                    "[desktop.portal.gecko].chat_url = 'http://localhost:80' carries a port literal; use ${MIOS_PORTS_*}",
                    "[desktop.portal.gecko.layout].tint = '#fff' carries a colour literal; colours come from [colors]",
                ],
            ),
            (
                "what the spec must say",
                PORTAL,
                &[
                    Swap(SSOT, "\nname = \"P\"", ""),
                    Swap(SSOT, "vendor = \"M\"", "vendor = \"\""),
                    Swap(SSOT, "layout = {}\npolicies = {}\nai = {}", "policies = 5"),
                    Swap(SSOT, "~/.mp", "~/.other"),
                    Swap(SSOT, "icon.png", "gone.png"),
                    Swap(SSOT, "mica = true", "mica = 1"),
                ],
                &[
                    "[desktop.portal.gecko].name is missing",
                    "[desktop.portal.gecko].vendor is missing",
                    "[desktop.portal.gecko.layout] is missing",
                    "[desktop.portal.gecko.policies] is missing",
                    "[desktop.portal.gecko.ai] is missing",
                    "[desktop.portal.gecko].profile_root must be ~/.<profile_name> (where runtime --profile puts it)",
                    "[desktop.portal.gecko].icon_source 'gone.png' does not exist",
                    "[desktop.portal.gecko.windows].mica must be true or false (widget.windows.mica)",
                ],
            ),
            (
                "a spec under another name",
                PORTAL,
                &[Swap(SSOT, "[desktop.portal.gecko]", "[desktop.portal.gecko_probe]")],
                NO_SPEC,
            ),
            (
                "no builder table",
                PORTAL,
                &[Swap(SSOT, "[desktop.portal.builder]", "[other]")],
                NO_SPEC,
            ),
            ("a backdrop that is a switch", PORTAL, &[Swap(SSOT, "backdrop = 2", "backdrop = true")], BACKDROP),
            (
                "a backdrop that is a name",
                PORTAL,
                &[Swap(SSOT, "backdrop = 2", "backdrop = \"acrylic\"")],
                BACKDROP,
            ),
            ("a backdrop out of range", PORTAL, &[Swap(SSOT, "backdrop = 2", "backdrop = 4")], BACKDROP),
            (
                "an install folder that is not audited",
                PORTAL,
                &[Swap(SSOT, "audit_scopes = [\"usr/lib/mios/portal\"]", "audit_scopes = []")],
                &["[build.native.linux].audit_scopes does not audit 'usr/lib/mios/portal'"],
            ),
            (
                "no linkage exception for it",
                PORTAL,
                &[Swap(SSOT, "\nscope = \"usr/lib/mios/portal\"", "\nscope = \"usr/lib/other\"")],
                &["no [[build.native.linux.exceptions]] is scoped to 'usr/lib/mios/portal'"],
            ),
            (
                "an exception without its library",
                PORTAL,
                &[Swap(SSOT, "\"libxul.so\", ", "")],
                &["the 'usr/lib/mios/portal' linkage exception does not name 'libxul.so'"],
            ),
            (
                "an exception without its helper and the browser, and without a reason",
                PORTAL,
                &[
                    Swap(SSOT, "[\"mios-portal\", \"libxul.so\", \"plugin-container\"]", "[\"libxul.so\"]"),
                    Swap(SSOT, "\"upstream\"", "\" \""),
                ],
                &[
                    "the 'usr/lib/mios/portal' linkage exception has no reason",
                    "the 'usr/lib/mios/portal' linkage exception does not name 'mios-portal'",
                    "the 'usr/lib/mios/portal' linkage exception does not name 'plugin-container'",
                ],
            ),
            (
                "an exception for one binary",
                PORTAL,
                &[Swap(
                    SSOT,
                    "binaries = [\"mios-portal\", ",
                    "binary = \"mios-portal\"\nbinaries = [",
                )],
                PORTAL_OK,
            ),
            (
                "a second exception whose binaries are no list",
                PORTAL,
                &[
                    Swap(SSOT, "\"libxul.so\", ", ""),
                    Swap(SSOT, "[build.phases]", "[[build.native.linux.exceptions]]\nscope = \"usr/lib/mios/portal\"\nreason = \"r\"\nbinaries = 5\n[build.phases]"),
                ],
                &[
                    "the 'usr/lib/mios/portal' linkage exception's binaries is not a list of names",
                    "the 'usr/lib/mios/portal' linkage exception does not name 'libxul.so'",
                ],
            ),
            (
                "a surface missing from the registry, and one under another name",
                PORTAL,
                &[
                    Swap(SSOT, "portal-chrome = {}", "other = { target = \"src/mios-portal/other.css\", template = \"t/portal-surfer.json.tmpl\" }"),
                    Write("src/mios-portal/other.css", ""),
                ],
                &[
                    "[dotfiles.registry.other] renders into src/mios-portal/ but is not named portal-*",
                    "[dotfiles.registry.portal-chrome] is missing",
                ],
            ),
            (
                "no template",
                PORTAL,
                &[Without(TEMPLATE)],
                &["portal template t/portal-surfer.json.tmpl is missing"],
            ),
            (
                "a template that pins its version",
                PORTAL,
                &[Swap(TEMPLATE, "{\"version\": \"@BUILD:firefox_version@\"", "{\"version\": \"158.0\"")],
                &[
                    "t/portal-surfer.json.tmpl:1: literal version '158.0' -- it must come from the SSOT",
                    "t/portal-surfer.json.tmpl: \"version\": \"@BUILD:firefox_version@\" is gone -- surfer.json versions are filled at build time only",
                ],
            ),
            (
                "literals of every kind in a template",
                PORTAL,
                &[Append(TEMPLATE, "\n158.0.1esr #ff8800 http://a:80/\nrgba( 1 2.10.3 localhost:80")],
                &[
                    "t/portal-surfer.json.tmpl:2: literal version '158.0.1esr' -- it must come from the SSOT",
                    "t/portal-surfer.json.tmpl:2: literal colour '#ff8800' -- it must come from the SSOT",
                    "t/portal-surfer.json.tmpl:2: literal port '://a:80' -- it must come from the SSOT",
                    "t/portal-surfer.json.tmpl:3: literal version '2.10.3' -- it must come from the SSOT",
                    "t/portal-surfer.json.tmpl:3: literal colour 'rgba( 1' -- it must come from the SSOT",
                    "t/portal-surfer.json.tmpl:3: literal port 'localhost:8' -- it must come from the SSOT",
                ],
            ),
            (
                "build options where they belong",
                PORTAL,
                &[
                    Write("usr/share/mios/theme/templates/portal-lane-full.mozconfig.tmpl", "# --enable-linker=lld\n"),
                    Write("usr/share/mios/theme/templates/portal-mozconfig-linux.tmpl", "mios_portal_compile_options=\"--enable-linker=lld\"\n"),
                    Write("usr/share/mios/theme/templates/portal-mozconfig-windows.tmpl", "mios_portal_compile_options=\"\"\n"),
                ],
                PORTAL_OK,
            ),
            (
                "a linker named for every system, and options not set",
                PORTAL,
                &[
                    Write("usr/share/mios/theme/templates/portal-lane-full.mozconfig.tmpl", "ac_add_options --enable-linker=lld\n"),
                    Write("usr/share/mios/theme/templates/portal-mozconfig-linux.tmpl", "# mios_portal_compile_options=\"\"\n"),
                    Write("usr/share/mios/theme/templates/portal-mozconfig-windows.tmpl", "mios_portal_compile_options=\"--enable-linker=lld\"\n"),
                ],
                &[
                    "usr/share/mios/theme/templates/portal-lane-full.mozconfig.tmpl: --enable-linker belongs to the Linux mozconfig's mios_portal_compile_options only",
                    "usr/share/mios/theme/templates/portal-mozconfig-windows.tmpl: --enable-linker belongs to the Linux mozconfig's mios_portal_compile_options only",
                    "usr/share/mios/theme/templates/portal-mozconfig-linux.tmpl: sets no mios_portal_compile_options (the full lane applies it)",
                ],
            ),
            (
                "no product tree",
                PORTAL,
                &[Without("src/mios-portal")],
                &["src/mios-portal/ is missing -- render it (mios-dotfiles-render render portal-...)"],
            ),
            (
                "files nothing renders, and one gone",
                PORTAL,
                &[
                    Write("src/mios-portal/src/new.js", "/* https://mozilla.org/MPL/2.0/ */"),
                    Write("src/mios-portal/new.cpp", ""),
                    Without(VERBATIM[1]),
                ],
                &[
                    "src/mios-portal/new.cpp: not a product-tree file type (patch/js/css/ftl/json/cfg/mozconfig only)",
                    "src/mios-portal/src/new.js: neither rendered by [dotfiles.registry.portal-*] nor a verbatim Surfer resource",
                    "src/mios-portal/src/new.js: no MPL-2.0 header (surfer license-check)",
                    "src/mios-portal/src/browser/themes/shared/jar-inc-mn.patch: missing from the product tree",
                ],
            ),
            (
                "a colour in a file kept as it is, though the palette has it",
                PORTAL,
                &[Append(VERBATIM[0], "#102030")],
                &["src/mios-portal/src/browser/themes/shared/browser-shared-css.patch:2: literal colour '#102030' -- it must come from the SSOT"],
            ),
            (
                "a colour, hosts and a token in a rendered file",
                PORTAL,
                &[Write(
                    RENDERED,
                    "a\x0cx=#102030 #ff8800\nhttps://a.mozilla.org/b.firefox.com/mozilla.org/MPL/2.0\nx mlpa.fastly.net @MIOS:x@",
                )],
                &[
                    "src/mios-portal/surfer.json:3: Mozilla cloud/telemetry host 'https://a.mozilla.org/b.firefox.com' is forbidden in MiOS-Portal (Law 5)",
                    "src/mios-portal/surfer.json:4: Mozilla AI host 'mlpa.fastly.net' is forbidden in MiOS-Portal (Law 5)",
                    "src/mios-portal/surfer.json:2: literal colour '#ff8800' is not in [colors] SSOT palette (hex-leak task_2036)",
                    "src/mios-portal/surfer.json: carries an unrendered @MIOS: token",
                ],
            ),
            (
                "every kind of forbidden host",
                PORTAL,
                &[Write(
                    RENDERED,
                    "\"https://ml.mozilla.org/v1\"\n\"wss://smartwindow.fastly-mlpa.net/ws\"\n\"fastly-mlpa.net\"\n\"https://mozilla.ai/chat\"\n\"model-hub.mozilla.ai\"\n",
                )],
                &[
                    "src/mios-portal/surfer.json:1: Mozilla cloud/telemetry host 'https://ml.mozilla.org' is forbidden in MiOS-Portal (Law 5)",
                    "src/mios-portal/surfer.json:2: Mozilla AI host 'wss://smartwindow.fastly-mlpa.net/ws' is forbidden in MiOS-Portal (Law 5)",
                    "src/mios-portal/surfer.json:3: Mozilla AI host 'fastly-mlpa.net' is forbidden in MiOS-Portal (Law 5)",
                    "src/mios-portal/surfer.json:4: Mozilla cloud/telemetry host 'https://mozilla.ai' is forbidden in MiOS-Portal (Law 5)",
                    "src/mios-portal/surfer.json:5: Mozilla AI host 'model-hub.mozilla.ai' is forbidden in MiOS-Portal (Law 5)",
                ],
            ),
            (
                "a phase of another class, with fallbacks of its own",
                PORTAL,
                &[Write(
                    PHASE,
                    "# MIOS_APPLY_CLASS=bake\n# npx surfer\nV=153.0\nnpx surfer download\n: \"${BG:=#123456}\"\nMIOS_SURFER_NAME=x\n",
                )],
                &[
                    "automation/67-p.sh: MIOS_APPLY_CLASS=bake but [build.phases] says 'universal'",
                    "automation/67-p.sh:6: a MIOS_SURFER_* default",
                    "automation/67-p.sh:4: an in-image Gecko fetch or compile (Law 12)",
                    "automation/67-p.sh:5: a colour fallback",
                    "automation/67-p.sh:3: a version fallback",
                ],
            ),
            (
                "a phase that names no class",
                PORTAL,
                &[Write(PHASE, "true\n")],
                &["automation/67-p.sh: MIOS_APPLY_CLASS=None but [build.phases] says 'universal'"],
            ),
            (
                "a phase that is not registered",
                PORTAL,
                &[Swap(SSOT, "{ script = \"67-p.sh\"", "{ script = \"68-p.sh\"")],
                &["[build.phases] has no phase for '67-p.sh'"],
            ),
            (
                "a phase without its script",
                PORTAL,
                &[Without(PHASE)],
                &["automation/67-p.sh is missing"],
            ),
            (
                "no SSOT",
                PORTAL,
                &[Without(SSOT)],
                &["cannot run: usr/share/mios/mios.toml is missing, so nothing was checked"],
            ),
            (
                "an SSOT that is not TOML",
                PORTAL,
                &[Write(SSOT, "[colors\n")],
                &["cannot run: <root>/usr/share/mios/mios.toml: TOML parse error*"],
            ),
            ("palette colours only where they are exempt", LEAK, &[], LEAK_OK),
            (
                "a palette colour",
                LEAK,
                &[Write("tool", "x\r\nc=#AABBCC#102030\u{301}\r\n#102030é")],
                &["Violation: tool:2: hardcoded palette colour #102030 -- render it from [colors] via a theme template, or list the file in [security.hex_literal_allowlist]"],
            ),
            (
                "files the gate compares with their rendering",
                LEAK,
                &[
                    Swap(SSOT, "[dotfiles.registry]", RENDERS),
                    Write("rendered/a", "#102030"),
                    Write("rendered/b", "#102030"),
                    Write("rendered/c", "#102030"),
                ],
                &["clean: no palette hex outside templates, fixtures, checked renderings and the allowlist (18 tracked files)"],
            ),
            (
                "a rendering no check compares, one in part and a copy beside one",
                LEAK,
                &[
                    Swap(SSOT, "[dotfiles.registry]", RENDERS),
                    Write("rendered/a.old", "#102030"),
                    Write("rendered/part", "#102030"),
                    Write("rendered/unchecked", "#102030"),
                ],
                &[
                    "Violation: rendered/a.old:1: hardcoded palette colour #102030 -- render it from [colors] via a theme template, or list the file in [security.hex_literal_allowlist]",
                    "Violation: rendered/part:1: hardcoded palette colour #102030 -- render it from [colors] via a theme template, or list the file in [security.hex_literal_allowlist]",
                    "Violation: rendered/unchecked:1: hardcoded palette colour #102030 -- render it from [colors] via a theme template, or list the file in [security.hex_literal_allowlist]",
                ],
            ),
            (
                "one in other letter case",
                LEAK,
                &[Swap(SSOT, "#102030", "#36A45B"), Write("tool", "#36a45b")],
                &["Violation: tool:1: hardcoded palette colour #36a45b -- render it from [colors] via a theme template, or list the file in [security.hex_literal_allowlist]"],
            ),
            (
                "a file whose name only begins like an exempt one",
                LEAK,
                &[Write("old/a.css.new", "#102030")],
                &["Violation: old/a.css.new:1: hardcoded palette colour #102030 -- render it from [colors] via a theme template, or list the file in [security.hex_literal_allowlist]"],
            ),
            (
                "a file git does not track, and one that is gone",
                LEAK,
                &[Untracked("new", "#102030"), Gone("bin")],
                LEAK_OK,
            ),
            (
                "no palette",
                LEAK,
                &[Swap(SSOT, "\"#102030\"", "\"red\"")],
                &["[colors] declares no #RRGGBB palette"],
            ),
            ("exemptions that are no list", LEAK, &[Swap(SSOT, EXEMPT, "'a'")], NOT_REGEXES),
            ("an exemption that is no text", LEAK, &[Swap(SSOT, EXEMPT, "['a', 5]")], NOT_REGEXES),
            (
                "an exemption that is no pattern",
                LEAK,
                &[Swap(SSOT, EXEMPT, "['(']")],
                &["cannot run: regex parse error*"],
            ),
            (
                "a tree that is no checkout",
                LEAK,
                &[Gone(".git")],
                &["clean: skipped: not a git checkout, so there is no tracked file to scan"],
            ),
            (
                "a checkout git cannot list",
                LEAK,
                &[Gone(".git/HEAD")],
                &["cannot run: git ls-files failed in <root>*"],
            ),
            (
                "no SSOT",
                LEAK,
                &[Without(SSOT)],
                &["cannot run: cannot read the SSOT: <root>/usr/share/mios/mios.toml: No such file*"],
            ),
            (
                "an SSOT that is not TOML",
                LEAK,
                &[Write(SSOT, "[colors\n")],
                &["cannot run: cannot read the SSOT: <root>/usr/share/mios/mios.toml: TOML parse error*"],
            ),
        ];
        verify(CHECKS, &TREE, ROWS);
    }
}
