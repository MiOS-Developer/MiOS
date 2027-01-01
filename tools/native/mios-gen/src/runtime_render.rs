// AI-hint: In-process renderers behind `mios-gen render-tmux-theme --runtime`: the Oh My Posh prompt (ex theme_sync.py --render-prompt) and the tmux keybindings (ex mios-unit-gen subprocess). No subprocess, no interpreter.
// AI-doc: usr/share/doc/mios/manual/tools.md
// AI-related: usr/share/mios/theme/templates/oh-my-posh.omp.json.tmpl, usr/share/mios/mios.toml, tools/native/mios-gen/src/terminal.rs

#![forbid(unsafe_code)]

use regex::Regex;
use serde_json::Value;
use std::fs;
use std::path::Path;

/// The one file the keybindings projection contributes to `tmux.conf`.
pub const KEYS_PATH: &str = "usr/share/mios/tmux/mios-keys.tmux.conf";

/// `@MIOS:<token>@` substitution for the prompt template: `[colors]` tokens and `<token>.hex`
/// (the bare RRGGBB). An unknown token fails the render, as the dotfiles renderer does.
fn substitute(text: &str, merged: &toml::Value) -> Result<String, String> {
    let re = Regex::new(r"@MIOS:([a-z0-9_.-]+)@").map_err(|e| e.to_string())?;
    let colors = merged.get("colors").and_then(toml::Value::as_table);
    let hex = Regex::new(r"^#[0-9A-Fa-f]{6}$").map_err(|e| e.to_string())?;
    let mut out = String::with_capacity(text.len());
    let mut last = 0;
    for caps in re.captures_iter(text) {
        let whole = caps.get(0).ok_or("regex capture")?;
        let tok = &caps[1];
        let lookup = |k: &str| colors.and_then(|c| c.get(k)).and_then(toml::Value::as_str);
        let value = match tok.strip_suffix(".hex") {
            Some(base) if lookup(base).is_some_and(|v| hex.is_match(v)) => {
                lookup(base).unwrap_or_default()[1..].to_string()
            }
            _ => lookup(tok)
                .ok_or_else(|| {
                    format!("unknown theme/dotfile token @MIOS:{tok}@ (not in [colors])")
                })?
                .to_string(),
        };
        out.push_str(&text[last..whole.start()]);
        out.push_str(&value);
        last = whole.end();
    }
    out.push_str(&text[last..]);
    Ok(out)
}

/// Python `json.dumps(ensure_ascii=True)` escaping applied to pretty serde output: every
/// non-ASCII character occurs inside a string, so rewriting characters is safe.
fn ascii_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        if c.is_ascii() {
            out.push(c);
        } else {
            let mut buf = [0u16; 2];
            for unit in c.encode_utf16(&mut buf) {
                out.push_str(&format!("\\u{unit:04x}"));
            }
        }
    }
    out
}

fn s<'a>(v: &'a Value, key: &str) -> Result<&'a str, String> {
    v.get(key)
        .and_then(Value::as_str)
        .ok_or_else(|| format!("[theme.prompt.ascii].{key} must be a string"))
}

/// Layered Oh My Posh prompt JSON: the template with the palette, then the ASCII fallback when
/// the glyph mode (or the remote/font rule) asks for it. Output matches `theme_sync.py`.
pub fn render_prompt(root: &Path, merged: &toml::Value, remote: bool) -> Result<String, String> {
    let rel = merged
        .pointer_str(&["dotfiles", "registry", "oh-my-posh", "template"])
        .ok_or("missing [dotfiles.registry.oh-my-posh].template")?;
    let tmpl = root.join(rel);
    let raw = fs::read_to_string(&tmpl).map_err(|e| format!("{}: {e}", tmpl.display()))?;
    let mut prompt: Value = serde_json::from_str(&substitute(&raw, merged)?)
        .map_err(|e| format!("prompt template is not JSON after substitution: {e}"))?;
    let settings = serde_json::to_value(
        merged
            .get("theme")
            .and_then(|t| t.get("prompt"))
            .ok_or("missing [theme.prompt]")?,
    )
    .map_err(|e| e.to_string())?;
    let mode = s(
        &settings,
        if remote {
            "remote_glyph_mode"
        } else {
            "glyph_mode"
        },
    )
    .map_err(|_| "[theme.prompt] glyph modes must be strings".to_string())?;
    if !matches!(mode, "auto" | "nerd" | "ascii") {
        return Err("[theme.prompt] glyph modes must be auto, nerd or ascii".into());
    }
    let family = merged
        .pointer_str(&["theme", "font", "family"])
        .ok_or("missing [theme.font].family")?;
    if mode == "ascii" || (mode == "auto" && (remote || !family.to_lowercase().contains("nerd"))) {
        let a = settings
            .get("ascii")
            .ok_or("missing [theme.prompt.ascii]")?;
        let (leader, closer, sep) = (s(a, "leader")?, s(a, "closer")?, s(a, "separator")?);
        let (branch, commit, change) = (
            s(a, "git_branch")?,
            s(a, "git_commit")?,
            s(a, "git_change")?,
        );
        let blocks = prompt
            .get_mut("blocks")
            .and_then(Value::as_array_mut)
            .ok_or("prompt template lacks blocks")?;
        for block in blocks {
            let segments = block
                .get_mut("segments")
                .and_then(Value::as_array_mut)
                .ok_or("prompt block lacks segments")?;
            for seg in segments {
                let obj = seg
                    .as_object_mut()
                    .ok_or("prompt segment must be an object")?;
                let style = obj
                    .get("style")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                let kind = obj
                    .get("type")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                if style == "powerline" {
                    obj.insert("style".into(), "plain".into());
                    obj.shift_remove("powerline_symbol");
                }
                match kind.as_str() {
                    "text" => {
                        obj.insert("template".into(), leader.into());
                    }
                    "status" => {
                        obj.insert("template".into(), closer.into());
                    }
                    "git" => {
                        let props = obj
                            .entry("properties")
                            .or_insert_with(|| Value::Object(Default::default()))
                            .as_object_mut()
                            .ok_or("git properties must be an object")?;
                        props.insert("fetch_upstream_icon".into(), false.into());
                        props.insert("branch_icon".into(), branch.into());
                        props.insert("commit_icon".into(), commit.into());
                        let t = obj.get("template").and_then(Value::as_str).unwrap_or("");
                        let t = t.replace("{{ .UpstreamIcon }}", "").replace('✎', change);
                        obj.insert("template".into(), t.into());
                    }
                    _ => {}
                }
                let plain = obj.get("style").and_then(Value::as_str) == Some("plain");
                if plain && kind != "text" && kind != "status" {
                    let t = obj.get("template").and_then(Value::as_str).unwrap_or("");
                    obj.insert("template".into(), format!("{t}{sep}").into());
                }
            }
        }
    }
    let pretty = serde_json::to_string_pretty(&prompt).map_err(|e| e.to_string())?;
    Ok(ascii_escape(&pretty) + "\n")
}

trait PointerStr {
    fn pointer_str(&self, path: &[&str]) -> Option<&str>;
}

impl PointerStr for toml::Value {
    fn pointer_str(&self, path: &[&str]) -> Option<&str> {
        let mut cur = self;
        for k in path {
            cur = cur.get(*k)?;
        }
        cur.as_str()
    }
}

/// The tmux keybindings text, rendered in-process by the `mios_unit_gen` library the standalone
/// binary wraps. `payload` is the same reduced document the binary read from its temp file.
pub fn render_keys(payload: &Value) -> Result<String, String> {
    let ssot = toml::to_string(payload).map_err(|e| e.to_string())?;
    let mut out = mios_unit_gen::render_keybindings(&ssot).map_err(|e| e.to_string())?;
    out.remove(KEYS_PATH)
        .ok_or_else(|| format!("keybindings render lacks {KEYS_PATH}"))
}
