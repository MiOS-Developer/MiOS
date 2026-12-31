// AI-hint: `miosd env`: lists the layered MIOS_* environment (process env, env layer files, then the mios-resolver TOML projection). Port of usr/libexec/mios/system-env.sh (task 1683); output shapes match the bash verb.
// AI-related: usr/libexec/mios/system-env.sh, tools/native/mios-resolver/src/lib.rs, usr/lib/mios/userenv.sh, src/mios-rs/miosd/src/cli.rs
//
// Layer order (later wins), as system-env.sh sourced them: ~/.env.mios, /etc/mios/env.d/*.env (sorted),
// /etc/mios/install.env, ~/.config/mios/env; the resolved mios.toml projection is applied last.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

pub struct Layers {
    pub files: Vec<PathBuf>,
}

impl Layers {
    /// `home` and `etc` are parameters so a scratch root can stand in for the host.
    pub fn discover(home: &Path, etc_mios: &Path) -> Self {
        let mut files = vec![home.join(".env.mios")];
        let mut d: Vec<PathBuf> = std::fs::read_dir(etc_mios.join("env.d"))
            .map(|rd| {
                rd.filter_map(|e| e.ok().map(|e| e.path()))
                    .filter(|p| p.extension().is_some_and(|x| x == "env"))
                    .collect()
            })
            .unwrap_or_default();
        d.sort();
        files.extend(d);
        files.push(etc_mios.join("install.env"));
        files.push(home.join(".config/mios/env"));
        Layers { files }
    }
}

/// KEY=VALUE lines of a sourced env file; `export` prefix and one level of quotes are honoured.
pub fn parse_layer(text: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    for line in text.lines() {
        let t = line.trim_start();
        if t.starts_with('#') {
            continue;
        }
        let t = t.strip_prefix("export ").map(str::trim_start).unwrap_or(t);
        let Some((k, v)) = t.split_once('=') else {
            continue;
        };
        if k.is_empty() || !k.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
            continue;
        }
        let v = v.trim_end();
        let v = if v.len() >= 2
            && ((v.starts_with('"') && v.ends_with('"'))
                || (v.starts_with('\'') && v.ends_with('\'')))
        {
            &v[1..v.len() - 1]
        } else {
            v
        };
        out.push((k.to_string(), v.to_string()));
    }
    out
}

pub struct Resolved {
    pub vars: BTreeMap<String, String>,
    pub source: BTreeMap<String, String>,
}

pub fn resolve(
    process: impl Iterator<Item = (String, String)>,
    layers: &Layers,
    toml: BTreeMap<String, String>,
) -> Resolved {
    let mut vars = BTreeMap::new();
    let mut source = BTreeMap::new();
    for (k, v) in process.filter(|(k, _)| k.starts_with("MIOS_")) {
        vars.insert(k, v);
    }
    for f in &layers.files {
        let Ok(text) = std::fs::read_to_string(f) else {
            continue;
        };
        for (k, v) in parse_layer(&text) {
            if k.starts_with("MIOS_") {
                source.insert(k.clone(), f.display().to_string());
                vars.insert(k, v);
            }
        }
    }
    for (k, v) in toml {
        if k.starts_with("MIOS_") {
            vars.insert(k, v);
        }
    }
    Resolved { vars, source }
}

/// bash `printf %q`.
pub fn shell_quote(s: &str) -> String {
    if s.is_empty() {
        return "''".into();
    }
    if s.chars().any(|c| c.is_control()) {
        let mut o = String::from("$'");
        for c in s.chars() {
            match c {
                '\n' => o.push_str("\\n"),
                '\t' => o.push_str("\\t"),
                '\r' => o.push_str("\\r"),
                '\'' => o.push_str("\\'"),
                '\\' => o.push_str("\\\\"),
                c if c.is_control() => o.push_str(&format!("\\{:03o}", c as u32)),
                c => o.push(c),
            }
        }
        o.push('\'');
        return o;
    }
    let mut o = String::new();
    for (i, c) in s.chars().enumerate() {
        let safe = c.is_ascii_alphanumeric()
            || "_@%+=:,./-".contains(c)
            || (!c.is_ascii() && c != '\u{a0}');
        if !safe || (i == 0 && c == '~') {
            o.push('\\');
        }
        o.push(c);
    }
    o
}

fn json_escape(v: &str) -> String {
    v.replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('\n', "\\n")
        .replace('\t', "\\t")
}

pub const HELP: &str = "mios env: inspect the layered MIOS_* environment.\n\
Usage: mios env [--json | --explain | --unset | MIOS_VAR | --help]\n\
  (no argument)  print MIOS_KEY=value for every MIOS_* variable\n\
  --json         print them as one JSON object\n\
  --explain      show which layer file set each variable\n\
  --unset        print `unset MIOS_*` lines\n\
  MIOS_VAR       print the value of one variable\n";

/// Returns (stdout, stderr, exit code).
pub fn render(arg: Option<&str>, r: &Resolved) -> (String, String, i32) {
    match arg {
        Some("-h") | Some("--help") => (HELP.to_string(), String::new(), 0),
        Some("--json") => {
            let body: Vec<String> = r
                .vars
                .iter()
                .map(|(k, v)| format!("  \"{k}\": \"{}\"", json_escape(v)))
                .collect();
            (format!("{{\n{}\n}}\n", body.join(",\n")), String::new(), 0)
        }
        Some("--explain") => {
            let mut o = String::new();
            for (k, v) in &r.vars {
                let src = r
                    .source
                    .get(k)
                    .map(String::as_str)
                    .unwrap_or("runtime/default");
                o.push_str(&format!("{k:<32} = {v:<30} [{src}]\n"));
            }
            (o, String::new(), 0)
        }
        Some("--unset") => (
            r.vars.keys().map(|k| format!("unset {k}\n")).collect(),
            String::new(),
            0,
        ),
        None | Some("") => (
            r.vars
                .iter()
                .map(|(k, v)| format!("{k}={}\n", shell_quote(v)))
                .collect(),
            String::new(),
            0,
        ),
        Some(a) if a.starts_with("MIOS_") => (
            format!("{}\n", r.vars.get(a).map(String::as_str).unwrap_or("")),
            String::new(),
            0,
        ),
        Some(a) => (
            String::new(),
            format!(
                "mios-env: unknown argument {} (try --help)\n",
                shell_quote(a)
            ),
            2,
        ),
    }
}

pub fn run(arg: Option<String>) -> i32 {
    let home = PathBuf::from(std::env::var_os("HOME").unwrap_or_default());
    let layers = Layers::discover(&home, Path::new("/etc/mios"));
    let known = matches!(
        arg.as_deref(),
        None | Some("") | Some("--json" | "--explain" | "--unset")
    ) || arg.as_deref().is_some_and(|a| a.starts_with("MIOS_"));
    let toml = if known {
        mios_resolver::resolve_env(None).unwrap_or_default()
    } else {
        BTreeMap::new()
    };
    let r = resolve(std::env::vars(), &layers, toml);
    let (out, err, code) = render(arg.as_deref(), &r);
    print!("{out}");
    eprint!("{err}");
    code
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn quote_matches_bash() {
        assert_eq!(shell_quote(""), "''");
        assert_eq!(shell_quote("a b"), "a\\ b");
        assert_eq!(shell_quote("x/y-1.2"), "x/y-1.2");
        assert_eq!(shell_quote("a\nb"), "$'a\\nb'");
    }
    #[test]
    fn layer_parse() {
        let v = parse_layer("# c\nexport MIOS_A=\"x y\"\nMIOS_B='1'\nbad line\n");
        assert_eq!(
            v,
            vec![
                ("MIOS_A".into(), "x y".into()),
                ("MIOS_B".into(), "1".into())
            ]
        );
    }
}
