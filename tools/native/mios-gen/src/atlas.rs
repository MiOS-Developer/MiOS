// AI-hint: SSOT projector and verifier for the MiOS Unified Mesh & Models Atlas (ADR-0021 gen category).
// AI-related: usr/share/doc/mios/reference/MiOS_Unified_Mesh_Models_Atlas.html, usr/share/mios/mios.toml [atlas] [layers], tools/native/mios-gen/src/atlas.rs
//
// The atlas is a self-contained HTML page. Its markup and script are hand-written; every FACT it
// shows comes from one JSON block this generator writes into it: the dotted SSOT keys listed in
// [atlas].sources, copied verbatim, plus each [[layers.rulings]] entry resolved against the key
// it names. The page derives its reference fleet, placement and failover model from that block,
// so it holds no literal port, name or count of its own. `--check` fails when the block differs
// from what the SSOT renders (Law 8).

use serde_json::{Map, Value as Json};
use std::fs;
use std::path::Path;
use toml::Value;

pub const TOML: &str = "usr/share/mios/mios.toml";
pub const VERSION_FILE: &str = "VERSION";
const TAG: &str = "generate-atlas";

// main.rs prefixes "Error: generate-atlas:" to every error it prints.
fn err(msg: String) -> (String, i32) {
    (msg, 1)
}

/// Resolve a dotted key against the parsed SSOT. Each segment is one table key.
pub fn lookup<'a>(data: &'a Value, dotted: &str) -> Option<&'a Value> {
    let mut cur = data;
    for seg in dotted.split('.') {
        cur = cur.as_table()?.get(seg)?;
    }
    Some(cur)
}

fn to_json(v: &Value) -> Json {
    match v {
        Value::String(s) => Json::String(s.clone()),
        Value::Integer(i) => Json::from(*i),
        Value::Float(f) => serde_json::Number::from_f64(*f)
            .map(Json::Number)
            .unwrap_or(Json::Null),
        Value::Boolean(b) => Json::Bool(*b),
        Value::Datetime(d) => Json::String(d.to_string()),
        Value::Array(a) => Json::Array(a.iter().map(to_json).collect()),
        Value::Table(t) => {
            let mut m = Map::new();
            for (k, v) in t {
                m.insert(k.clone(), to_json(v));
            }
            Json::Object(m)
        }
    }
}

/// Insert `value` at the dotted path inside `root`, creating objects on the way.
fn insert_path(root: &mut Map<String, Json>, dotted: &str, value: Json) {
    let segs: Vec<&str> = dotted.split('.').collect();
    let mut cur = root;
    for (i, seg) in segs.iter().enumerate() {
        if i + 1 == segs.len() {
            cur.insert((*seg).to_string(), value);
            return;
        }
        let entry = cur
            .entry((*seg).to_string())
            .or_insert_with(|| Json::Object(Map::new()));
        if !entry.is_object() {
            *entry = Json::Object(Map::new());
        }
        cur = entry.as_object_mut().expect("object just ensured");
    }
}

/// The text a TOML scalar compares as against a ruling's `aligned` value.
fn scalar_text(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Integer(i) => i.to_string(),
        Value::Float(f) => f.to_string(),
        Value::Boolean(b) => b.to_string(),
        other => other.to_string(),
    }
}

fn str_key<'a>(t: &'a Value, k: &str) -> &'a str {
    t.get(k).and_then(Value::as_str).unwrap_or("")
}

/// Each ruling resolved: what the key it names holds now, and whether that meets the target.
pub fn resolve_rulings(data: &Value) -> Result<Json, String> {
    let mut out = Vec::new();
    let rulings = lookup(data, "layers.rulings")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    for r in &rulings {
        let now_key = str_key(r, "now");
        let aligned = str_key(r, "aligned");
        let mut m = Map::new();
        m.insert("topic".into(), Json::String(str_key(r, "topic").into()));
        m.insert("target".into(), Json::String(str_key(r, "target").into()));
        m.insert("now_key".into(), Json::String(now_key.into()));
        let status = if now_key.is_empty() {
            m.insert("now".into(), Json::Null);
            "no-key"
        } else {
            let v = lookup(data, now_key).ok_or_else(|| {
                format!(
                    "[[layers.rulings]] '{}' names {now_key}, which the SSOT does not define",
                    str_key(r, "topic")
                )
            })?;
            m.insert("now".into(), to_json(v));
            if aligned.is_empty() {
                "review"
            } else if scalar_text(v) == aligned {
                "aligned"
            } else {
                "pending"
            }
        };
        m.insert("status".into(), Json::String(status.into()));
        out.push(Json::Object(m));
    }
    Ok(Json::Array(out))
}

/// The JSON document the page reads: meta, every [atlas].sources key, and the resolved rulings.
pub fn build(data: &Value, version: &str) -> Result<Json, String> {
    let sources = lookup(data, "atlas.sources")
        .and_then(Value::as_array)
        .ok_or("[atlas].sources is missing")?;
    let mut ssot = Map::new();
    for s in sources {
        let key = s
            .as_str()
            .ok_or("[atlas].sources holds a non-string entry")?;
        let v = lookup(data, key).ok_or_else(|| {
            format!("[atlas].sources names {key}, which the SSOT does not define")
        })?;
        insert_path(&mut ssot, key, to_json(v));
    }
    let mut meta = Map::new();
    meta.insert("source".into(), Json::String(TOML.into()));
    meta.insert("generator".into(), Json::String("mios-gen atlas".into()));
    meta.insert("version".into(), Json::String(version.trim().into()));
    for k in ["reference_blades", "reference_extras"] {
        if let Some(v) = lookup(data, &format!("atlas.{k}")) {
            meta.insert(k.into(), to_json(v));
        }
    }
    if let Some(env) = lookup(data, "atlas.env").and_then(Value::as_table) {
        let mut m = Map::new();
        for (name, key) in env {
            let key = key.as_str().ok_or("[atlas].env holds a non-string key")?;
            let v = lookup(data, key).ok_or_else(|| {
                format!("[atlas].env maps {name} to {key}, which the SSOT does not define")
            })?;
            m.insert(name.clone(), to_json(v));
        }
        meta.insert("env".into(), Json::Object(m));
    }
    let mut doc = Map::new();
    doc.insert("meta".into(), Json::Object(meta));
    doc.insert("ssot".into(), Json::Object(ssot));
    doc.insert("rulings".into(), resolve_rulings(data)?);
    Ok(Json::Object(doc))
}

/// Serialise for an HTML <script> block as `window.<global> = <JSON>;`: a plain script runs in
/// every host, including previewers that re-inject the page's scripts and would execute a
/// `type="application/json"` block as code. Pretty, and with every '<' escaped so no SSOT string
/// can close the block or open a comment.
pub fn serialise(doc: &Json, global: &str) -> String {
    let text = serde_json::to_string_pretty(doc).expect("JSON from a TOML tree always serialises");
    format!("window.{global} = {};", text.replace('<', "\\u003c"))
}

/// Replace the interior of `<script id="{block_id}" data-ssot>...</script>`.
pub fn splice(html: &str, block_id: &str, body: &str) -> Result<String, String> {
    let open = format!("<script id=\"{block_id}\" data-ssot>");
    let start = html
        .find(&open)
        .ok_or_else(|| format!("the page has no {open} block"))?
        + open.len();
    let end = html[start..]
        .find("</script>")
        .ok_or_else(|| format!("the {block_id} block is not closed"))?
        + start;
    Ok(format!("{}\n{}\n{}", &html[..start], body, &html[end..]))
}

pub fn run_atlas(root: &Path, check: bool, json_mode: bool) -> Result<(), (String, i32)> {
    let text = fs::read_to_string(root.join(TOML))
        .map_err(|e| err(format!("cannot read the SSOT: {e}")))?;
    let data: Value =
        toml::from_str(&text).map_err(|e| err(format!("failed to parse TOML: {e}")))?;
    let version = fs::read_to_string(root.join(VERSION_FILE)).unwrap_or_default();
    let out = lookup(&data, "atlas.output")
        .and_then(Value::as_str)
        .ok_or_else(|| err("[atlas].output is missing".into()))?
        .to_string();
    let block_id = lookup(&data, "atlas.block_id")
        .and_then(Value::as_str)
        .ok_or_else(|| err("[atlas].block_id is missing".into()))?
        .to_string();
    let global = lookup(&data, "atlas.global")
        .and_then(Value::as_str)
        .ok_or_else(|| err("[atlas].global is missing".into()))?
        .to_string();
    let doc = build(&data, &version).map_err(err)?;
    let path = root.join(&out);
    let have = fs::read_to_string(&path)
        .map_err(|_| {
            err(format!(
                "{out} is missing: it carries the page, the generator only fills its block"
            ))
        })?
        .replace("\r\n", "\n");
    let want = splice(&have, &block_id, &serialise(&doc, &global)).map_err(err)?;
    if check {
        if have != want {
            return Err(err(format!(
                "{out} has drifted from the SSOT -- re-run mios-gen atlas"
            )));
        }
        if !json_mode {
            println!("[{TAG}] {out} matches the SSOT");
        }
        return Ok(());
    }
    if have != want {
        fs::write(&path, want.as_bytes())
            .map_err(|e| err(format!("failed to write {}: {e}", path.display())))?;
    }
    if !json_mode {
        println!("[{TAG}] wrote {out}");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ssot() -> Value {
        toml::from_str(
            r#"
            [atlas]
            sources = ["a.b", "c"]
            [a]
            b = { x = 1 }
            skipped = 2
            [c]
            d = "</script><!--"
            [layers]
            [[layers.rulings]]
            topic = "t1"
            target = "on"
            now = "a.b.x"
            aligned = "1"
            [[layers.rulings]]
            topic = "t2"
            target = "off"
            now = "a.b.x"
            aligned = "2"
            [[layers.rulings]]
            topic = "t3"
            target = "?"
            now = ""
            aligned = ""
            "#,
        )
        .unwrap()
    }

    #[test]
    fn embeds_only_listed_sources() {
        let doc = build(&ssot(), "1.0\n").unwrap();
        assert_eq!(doc["ssot"]["a"]["b"]["x"], 1);
        assert!(doc["ssot"]["a"].get("skipped").is_none());
        assert_eq!(doc["meta"]["version"], "1.0");
    }

    #[test]
    fn rulings_compare_against_the_named_key() {
        let doc = build(&ssot(), "").unwrap();
        let st: Vec<&str> = doc["rulings"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| r["status"].as_str().unwrap())
            .collect();
        assert_eq!(st, ["aligned", "pending", "no-key"]);
    }

    #[test]
    fn unknown_source_or_ruling_key_is_refused() {
        let mut d = ssot();
        d["atlas"]["sources"] = Value::Array(vec![Value::String("nope.key".into())]);
        assert!(build(&d, "").is_err());
        let mut d = ssot();
        d["layers"]["rulings"][0]["now"] = Value::String("a.missing".into());
        assert!(resolve_rulings(&d).is_err());
    }

    #[test]
    fn serialised_block_cannot_close_its_script() {
        let body = serialise(&build(&ssot(), "").unwrap(), "G");
        assert!(!body.contains('<'));
        let json = body
            .strip_prefix("window.G = ")
            .and_then(|b| b.strip_suffix(';'))
            .unwrap();
        let back: Json = serde_json::from_str(json).unwrap();
        assert_eq!(back["ssot"]["c"]["d"], "</script><!--");
    }

    #[test]
    fn splice_is_idempotent_and_keeps_the_page() {
        let page = "<p>a</p><script id=\"s\" data-ssot>old</script><p>b</p>";
        let once = splice(page, "s", "{}").unwrap();
        assert_eq!(splice(&once, "s", "{}").unwrap(), once);
        assert!(once.starts_with("<p>a</p>") && once.ends_with("<p>b</p>"));
        assert!(splice(page, "other", "{}").is_err());
    }
}
