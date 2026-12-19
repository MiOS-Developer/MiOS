// AI-hint: Renders the generated section index of naming-unification.md from the names registry (names.generated.txt) and checks the committed block against it.
// AI-related: usr/share/doc/mios/reference/naming-unification.md, usr/share/mios/names.generated.txt, tools/native/mios-gen/src/main.rs

//! naming-unification.md: the generated section index of the names registry.
//!
//! The block between BEGIN/END is rendered from `names.generated.txt` content
//! (`<toml.path>  <MIOS_ENV>` lines); the rest of the document stays prose.

pub const DOC: &str = "usr/share/doc/mios/reference/naming-unification.md";
const BEGIN: &str =
    "<!-- BEGIN GENERATED: names-registry (mios-gen names-registry; do not hand-edit) -->";
const END: &str = "<!-- END GENERATED: names-registry -->";

/// Section index in first-appearance order, markers included.
pub fn render_block(names: &str) -> String {
    let mut order: Vec<(&str, usize)> = Vec::new();
    let mut total = 0usize;
    for line in names.lines() {
        let mut parts = line.split_whitespace();
        let (Some(path), Some(_), None) = (parts.next(), parts.next(), parts.next()) else {
            continue;
        };
        let section = path.split('.').next().unwrap_or(path);
        total += 1;
        match order.iter_mut().find(|(s, _)| *s == section) {
            Some((_, n)) => *n += 1,
            None => order.push((section, 1)),
        }
    }
    let mut out = format!("{BEGIN}\n\nRegistry total: {total} keys.\n\n");
    out.push_str("| Section | Keys | Env prefix |\n|---|---|---|\n");
    for (section, n) in order {
        out.push_str(&format!(
            "| `{section}` | {n} | `MIOS_{}_` |\n",
            section.to_uppercase().replace('-', "_")
        ));
    }
    out.push_str(&format!("\n{END}"));
    out
}

fn span(doc: &str) -> Option<(usize, usize)> {
    let start = doc.find(BEGIN)?;
    let end = start + doc[start..].find(END)? + END.len();
    Some((start, end))
}

/// The document with its generated block replaced; None when it has no markers.
pub fn splice(doc: &str, names: &str) -> Option<String> {
    let (start, end) = span(doc)?;
    Some(format!("{}{}{}", &doc[..start], render_block(names), &doc[end..]))
}

/// True when the committed document already carries the fresh block.
pub fn is_fresh(doc: &str, names: &str) -> bool {
    span(doc).is_some_and(|(s, e)| doc[s..e] == render_block(names))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splice_makes_fresh_and_detects_edits() {
        let names = "a.x  MIOS_A_X\na.y  MIOS_A_Y\nb.z  MIOS_B_Z\n";
        let doc = format!("intro\n{BEGIN}\nold\n{END}\ntail\n");
        let fixed = splice(&doc, names).unwrap();
        assert!(is_fresh(&fixed, names));
        assert!(fixed.contains("| `a` | 2 | `MIOS_A_` |") && fixed.ends_with("tail\n"));
        assert!(!is_fresh(&fixed.replace("keys.", "keys!"), names));
        assert!(!is_fresh("no markers", names));
        assert!(splice("no markers", names).is_none());
    }
}
