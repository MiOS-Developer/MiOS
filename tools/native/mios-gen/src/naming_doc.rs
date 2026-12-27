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
/// Omits stored running totals and per-section key counts (GEN-01 / task_3867)
/// so concurrent PRs adding SSOT keys do not conflict on count rows.
pub fn render_block(names: &str) -> String {
    let mut order: Vec<&str> = Vec::new();
    for line in names.lines() {
        let mut parts = line.split_whitespace();
        let (Some(path), Some(_), None) = (parts.next(), parts.next(), parts.next()) else {
            continue;
        };
        let section = path.split('.').next().unwrap_or(path);
        if !order.contains(&section) {
            order.push(section);
        }
    }
    let mut out = format!("{BEGIN}\n\n| Section | Env prefix |\n|---|---|\n");
    for section in order {
        out.push_str(&format!(
            "| `{section}` | `MIOS_{}_` |\n",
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
    Some(format!(
        "{}{}{}",
        &doc[..start],
        render_block(names),
        &doc[end..]
    ))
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
        assert!(fixed.contains("| `a` | `MIOS_A_` |") && fixed.ends_with("tail\n"));
        assert!(!fixed.contains("Registry total:"));
        assert!(!is_fresh(&fixed.replace("MIOS_A_", "MIOS_X_"), names));
        assert!(!is_fresh("no markers", names));
        assert!(splice("no markers", names).is_none());
    }
}
