// AI-hint: Shared vendored/generated exclude for mios-template-conform -- parses [template_exclude].globs and tests a repo-relative path.
// AI-related: usr/share/mios/mios.toml, usr/libexec/mios/check-template-conformance, tools/native/mios-template-conform/src/main.rs

//! Twin of `exclude_globs` / `is_excluded` in `check-template-conformance`. A glob ending in `/`
//! names a directory component anywhere in the path; any other glob matches the whole path.
//! `*` and `?` are the only wildcards.

fn wild(pat: &[u8], s: &[u8]) -> bool {
    match pat.split_first() {
        None => s.is_empty(),
        Some((b'*', rest)) => (0..=s.len()).any(|i| wild(rest, &s[i..])),
        Some((b'?', rest)) => !s.is_empty() && wild(rest, &s[1..]),
        Some((c, rest)) => s.first() == Some(c) && wild(rest, &s[1..]),
    }
}

/// `[template_exclude].globs`; absent table = no exclusion, a malformed list is a config error.
pub fn parse(val: &toml::Value) -> Result<Vec<String>, String> {
    let Some(g) = val.get("template_exclude").and_then(|t| t.get("globs")) else {
        return Ok(Vec::new());
    };
    let err = || "[template_exclude].globs must be a list of non-empty strings".to_string();
    g.as_array()
        .ok_or_else(err)?
        .iter()
        .map(|v| {
            v.as_str()
                .filter(|s| !s.is_empty())
                .map(String::from)
                .ok_or_else(err)
        })
        .collect()
}

pub fn is_excluded(rel_path: &str, globs: &[String]) -> bool {
    let parts: Vec<&str> = rel_path.split('/').collect();
    globs.iter().any(|g| match g.strip_suffix('/') {
        Some(dir) if g.ends_with('/') => parts[..parts.len() - 1]
            .iter()
            .any(|d| wild(dir.as_bytes(), d.as_bytes())),
        _ => wild(g.as_bytes(), rel_path.as_bytes()),
    })
}
