// AI-hint: Compiles the SVG scanline and phosphor mask tiles inside the CRT shader to the exact area formulas beside them (`mios-gen shaderglass-scanlines [check|write|svg|masks]`).
// AI-related: usr/share/mios/shaderglass/crt/crt-geom.frag, Justfile, tools/native/mios-gen/src/main.rs

use regex::Regex;
use std::collections::{BTreeMap, BTreeSet};
use std::{fs, path::Path};

const SHADER: &str = "usr/share/mios/shaderglass/crt/crt-geom.frag";
const SVG: &str = "http://www.w3.org/2000/svg";
const MASKS: usize = 26;
const CONSTANTS: &str = "// MIOS_SCANLINE_CONSTANTS\n";
const MASK_BEGIN: &str = "// MIOS_MASK_BEGIN\n";
const MASK_END: &str = "// MIOS_MASK_END";

const STALE: &str = "Run just shaderglass-scanlines write";
const BAD_STRIPE: &str = "Expected one black full-width stripe in a transparent 1px-wide SVG tile";
const BAD_ATLAS: &str = "Incomplete CRT mask atlas";
const BAD_TILE: &str = "Invalid SVG mask geometry";
const BAD_CELL: &str = "Mask requires opaque unit RGB cells";
const BLACK_TILE: &str = "Incomplete or black tile";

/// What to print; the error is the whole refusal.
pub fn run(root: &Path, mode: &str) -> Result<String, String> {
    let path = root.join(SHADER);
    let failed = |e| format!("{}: {e}", path.display());
    let shader = fs::read_to_string(&path).map_err(failed)?;
    let shader = shader.replace("\r\n", "\n").replace('\r', "\n");
    let compiled = compile(&shader)?;
    match mode {
        "masks" => return Ok(format!("{}\n", block(&shader, "MIOS_MASK_SVG")?)),
        "svg" => return Ok(format!("{}\n", block(&shader, "MIOS_SCANLINE_SVG")?)),
        "write" => fs::write(&path, compiled).map_err(failed)?,
        "check" if compiled == shader => {}
        _ => return Err(STALE.into()),
    }
    Ok(String::new())
}

/// The shader with its generated parts made anew from its SVG comments.
fn compile(shader: &str) -> Result<String, String> {
    let constants = scanline(&parse(block(shader, "MIOS_SCANLINE_SVG")?)?)?;
    let (before, after) = split_at_only(shader, CONSTANTS)?;
    let (_, after) = after
        .split_once('\n')
        .ok_or(format!("{SHADER}: ends after {CONSTANTS}"))?;
    let shader_with_constants = format!("{before}{CONSTANTS}{constants}\n{after}");

    let atlas = parse(block(shader, "MIOS_MASK_SVG")?)?;
    if !atlas.is_svg("svg") || atlas.children.len() != MASKS {
        return Err(BAD_ATLAS.into());
    }
    let tiles = atlas.children.iter().enumerate();
    let masks = tiles
        .map(|(id, tile)| mask(id, tile))
        .collect::<Result<String, _>>()?;
    let (before, after) = split_at_only(&shader_with_constants, MASK_BEGIN)?;
    let (_, after) = after
        .split_once(MASK_END)
        .ok_or(format!("{SHADER}: no {MASK_END}"))?;
    Ok(format!("{before}{MASK_BEGIN}{masks}    {MASK_END}{after}"))
}

/// The text of the shader comment with this name.
fn block<'a>(shader: &'a str, name: &str) -> Result<&'a str, String> {
    let (_, rest) = shader
        .split_once(&format!("/* {name}\n"))
        .ok_or(format!("{SHADER}: no {name}"))?;
    let (block, _) = rest
        .split_once("\n*/")
        .ok_or(format!("{SHADER}: {name} does not end"))?;
    Ok(block)
}

fn split_at_only<'a>(text: &'a str, marker: &str) -> Result<(&'a str, &'a str), String> {
    let parts = text
        .split_once(marker)
        .filter(|(_, after)| !after.contains(marker));
    parts.ok_or(format!("{SHADER}: expected one {}", marker.trim_end()))
}

fn scanline(tile: &Element) -> Result<String, String> {
    let [rect] = &tile.children[..] else {
        return Err(BAD_STRIPE.into());
    };
    let heights = tile.number("height").zip(rect.number("height"));
    let (period, stripe) = heights.ok_or(BAD_STRIPE)?;
    let view = format!("0 0 1 {period}");
    let plain = tile.is(
        "svg",
        &[
            ("width", "1"),
            ("height", &period.to_string()),
            ("viewBox", &view),
        ],
    ) && rect.is(
        "rect",
        &[
            ("width", "1"),
            ("height", &stripe.to_string()),
            ("fill", "black"),
        ],
    ) && rect.children.is_empty();
    if !plain || stripe < 1 || stripe >= period || period > 64 {
        return Err(BAD_STRIPE.into());
    }
    Ok(format!(
        "const float miosPeriod = {period}.0, miosStripe = {stripe}.0;"
    ))
}

/// The branch of the shader that computes how much of each colour of this tile a pixel covers.
fn mask(id: usize, tile: &Element) -> Result<String, String> {
    let size = tile.number("width").zip(tile.number("height"));
    let (w, h) = size.ok_or(BAD_TILE)?;
    let (name, width, height) = (format!("mask-{id}"), w.to_string(), h.to_string());
    let y = (6 * id).to_string();
    let wanted = [
        ("id", &*name),
        ("width", &width),
        ("height", &height),
        ("y", &y),
    ];
    if !tile.is("svg", &wanted) || !(1..=16).contains(&w) || !(1..=6).contains(&h) {
        return Err(BAD_TILE.into());
    }
    let mut cells = BTreeMap::new();
    for rect in &tile.children {
        let (at, color) = cell(rect)
            .filter(|((x, y), _)| *x < w && *y < h)
            .ok_or(BAD_CELL)?;
        if cells.insert(at, color).is_some() {
            return Err(BAD_CELL.into());
        }
    }
    let lit: usize = cells.values().map(|color| color.matches('f').count()).sum();
    if cells.len() != w * h || lit == 0 {
        return Err(BLACK_TILE.into());
    }

    let mut code = format!("    if (layoutId == {id}) {{\n");
    code += &format!("        bright = {lit}.0 / {}.0;\n", 3 * w * h);
    for (axis, count) in [("x", w), ("y", h)] {
        for i in 0..count {
            let area = match count {
                1 => "1.0".into(),
                _ => format!("miosSVGArea(cell.{axis}, footprint.{axis}, {count}.0, {i}.0)"),
            };
            code += &format!("        float {axis}{i} = {area};\n");
        }
    }
    code += "        vec3 mask = vec3(0.0);\n";
    let colors: BTreeSet<&str> = cells
        .values()
        .copied()
        .filter(|color| *color != "#000")
        .collect();
    for color in colors {
        let rgb: Vec<&str> = color[1..]
            .chars()
            .map(|c| if c == 'f' { "1.0" } else { "0.0" })
            .collect();
        let covered = cells.iter().filter(|(_, c)| **c == color);
        let terms: Vec<String> = covered.map(|((x, y), _)| format!("x{x}*y{y}")).collect();
        code += &format!(
            "        mask += vec3({}) * ({});\n",
            rgb.join(", "),
            terms.join(" + ")
        );
    }
    Ok(code + "        return clamp(mask, 0.0, 1.0);\n    }\n")
}

/// Place and colour of a 1x1 cell whose red, green and blue are each off or full.
fn cell(rect: &Element) -> Option<((usize, usize), &str)> {
    let (x, y) = rect.number("x").zip(rect.number("y"))?;
    let color = rect.attributes.get("fill")?;
    let (left, top) = (x.to_string(), y.to_string());
    let wanted = [
        ("x", &*left),
        ("y", &top),
        ("width", "1"),
        ("height", "1"),
        ("fill", color),
    ];
    let on_or_off = color
        .strip_prefix('#')?
        .chars()
        .all(|c| matches!(c, '0' | 'f'));
    let plain = rect.is("rect", &wanted) && rect.children.is_empty();
    (plain && color.len() == 4 && on_or_off).then_some(((x, y), color))
}

#[derive(Default)]
struct Element {
    namespace: String,
    name: String,
    attributes: BTreeMap<String, String>,
    children: Vec<Element>,
}

impl Element {
    fn is_svg(&self, name: &str) -> bool {
        self.namespace == SVG && self.name == name
    }
    /// An SVG element with these attributes and no others.
    fn is(&self, name: &str, attributes: &[(&str, &str)]) -> bool {
        let same =
            |(key, value): &(&str, &str)| self.attributes.get(*key).is_some_and(|v| v == value);
        self.is_svg(name)
            && self.attributes.len() == attributes.len()
            && attributes.iter().all(same)
    }
    fn number(&self, attribute: &str) -> Option<usize> {
        self.attributes.get(attribute)?.parse().ok()
    }
}

/// Reads plain XML: elements, attributes, comments and text, which is dropped. Everything that is not
/// well formed is refused, and so are declarations, entities, CDATA and prefixed names.
fn parse(xml: &str) -> Result<Element, String> {
    let name = r"[A-Za-z_][A-Za-z0-9_.-]*";
    let value = r#"(?:"[^<&"]*"|'[^<&']*')"#;
    let attribute = format!(r"[ \t\n]+({name})[ \t\n]*=[ \t\n]*({value})");
    let comment = "<!--(?:[^-]|-[^-])*-->";
    let close = format!(r"</(?P<close>{name})[ \t\n]*>");
    let open = format!(r"<(?P<open>{name})(?P<attributes>(?:{attribute})*)[ \t\n]*(?P<empty>/?)>");
    let token = format!("^(?:{comment}|{close}|{open}|(?P<text>[^<&]+))");
    let pattern = |text: &str| Regex::new(text).map_err(|e| e.to_string());
    let (token, attribute) = (pattern(&token)?, pattern(&attribute)?);

    let (mut rest, mut document, mut open) = (xml, Element::default(), Vec::<Element>::new());
    while !rest.is_empty() {
        let line = xml[..xml.len() - rest.len()].matches('\n').count() + 1;
        let bad = |why: &str| format!("{SHADER}: SVG is not well-formed: line {line}: {why}");
        let found = token.captures(rest).ok_or_else(|| bad("invalid markup"))?;
        rest = &rest[found[0].len()..];
        let forbidden =
            |c| matches!(c, '\0'..='\u{8}' | '\u{b}'..='\u{1f}' | '\u{fffe}' | '\u{ffff}');
        if found[0].contains(forbidden) {
            return Err(bad("invalid character"));
        }
        let mut closed = None;
        if let Some(text) = found.name("text").map(|text| text.as_str()) {
            if text.contains("]]>") {
                return Err(bad("invalid text"));
            }
            if open.is_empty() && !text.trim_matches([' ', '\t', '\n']).is_empty() {
                return Err(bad("text outside the root element"));
            }
        } else if let Some(name) = found.name("open") {
            if open.is_empty() && !document.children.is_empty() {
                return Err(bad("a second root element"));
            }
            let mut element = Element {
                namespace: open
                    .last()
                    .map(|parent| parent.namespace.clone())
                    .unwrap_or_default(),
                name: name.as_str().into(),
                ..Element::default()
            };
            for pair in attribute.captures_iter(&found["attributes"]) {
                let value = pair[2][1..pair[2].len() - 1].to_string();
                if element.attributes.insert(pair[1].into(), value).is_some() {
                    return Err(bad("duplicate attribute"));
                }
            }
            if let Some(namespace) = element.attributes.remove("xmlns") {
                element.namespace = namespace;
            }
            match &found["empty"] {
                "/" => closed = Some(element),
                _ => open.push(element),
            }
        } else if let Some(name) = found.name("close") {
            closed = open.pop().filter(|element| element.name == name.as_str());
            if closed.is_none() {
                return Err(bad("mismatched tag"));
            }
        }
        if let Some(element) = closed {
            open.last_mut()
                .unwrap_or(&mut document)
                .children
                .push(element);
        }
    }
    let root = document.children.pop().filter(|_| open.is_empty());
    root.ok_or(format!(
        "{SHADER}: SVG is not well-formed: no complete root element"
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shipped() -> String {
        fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/../../../").to_owned() + SHADER)
            .unwrap()
    }
    /// The shipped shader with the first `from` replaced.
    fn with(from: &str, to: &str) -> String {
        let shader = shipped();
        assert!(shader.contains(from), "the shader has no {from}");
        shader.replacen(from, to, 1)
    }
    fn root(shader: &str) -> tempfile::TempDir {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join(SHADER);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, shader).unwrap();
        root
    }

    #[test]
    fn check_refuses_a_stale_shader_and_write_repairs_it() {
        let shader = shipped();
        let edits = [
            ("miosStripe = 1.0;", "miosStripe = 9.0;"),
            ("bright = 3.0 / 3.0", "bright = 1.0 / 3.0"),
            ("    if (layoutId == 25) {", "    if (layoutId == 99) {"),
        ];
        for (from, to) in edits {
            let root = root(&with(from, to));
            let read = || fs::read_to_string(root.path().join(SHADER)).unwrap();
            assert_eq!(run(root.path(), "check"), Err(STALE.into()), "{to}");
            assert!(read().contains(to), "check must not write");
            assert_eq!(run(root.path(), "write"), Ok(String::new()));
            assert_eq!(read(), shader, "{to}");
            assert_eq!(run(root.path(), "check"), Ok(String::new()));
        }
    }

    #[test]
    fn prints_either_svg_and_refuses_an_unknown_mode() {
        let root = root(&shipped());
        for (mode, tag) in [("svg", "MIOS_SCANLINE_SVG"), ("masks", "MIOS_MASK_SVG")] {
            let svg = run(root.path(), mode).unwrap();
            assert!(
                svg.starts_with("<svg ") && svg.ends_with("</svg>\n"),
                "{svg}"
            );
            assert!(shipped().contains(&format!("/* {tag}\n{svg}*/")));
        }
        assert_eq!(run(root.path(), "other"), Err(STALE.into()));
        let missing = run(&root.path().join("none"), "check").unwrap_err();
        assert!(missing.contains(SHADER), "{missing}");
    }

    #[test]
    fn a_changed_svg_changes_the_formulas() {
        let wider = with(
            "height=\"2\" viewBox=\"0 0 1 2\"",
            "height=\"64\" viewBox=\"0 0 1 64\"",
        );
        let compiled = compile(&wider).unwrap();
        assert!(compiled.contains("\nconst float miosPeriod = 64.0, miosStripe = 1.0;\n"));
        let compiled = compile(&with("fill=\"#fff\"", "fill=\"#0f0\"")).unwrap();
        let tile = "    if (layoutId == 0) {
        bright = 1.0 / 3.0;
        float x0 = 1.0;
        float y0 = 1.0;
        vec3 mask = vec3(0.0);
        mask += vec3(0.0, 1.0, 0.0) * (x0*y0);
        return clamp(mask, 0.0, 1.0);
    }
";
        assert!(compiled.contains(tile), "{compiled}");
    }

    #[test]
    fn refuses_every_bad_drawing_for_its_reason() {
        let stripe = r#"<rect width="1" height="1" fill="black"/>"#;
        let period = r#"width="1" height="2" viewBox="0 0 1 2""#;
        let first = r#"id="mask-0" width="1" height="1" y="0""#;
        let white = r##"<rect x="0" y="0" width="1" height="1" fill="#fff"/>"##;
        let second = r##"<rect x="1" y="0" width="1" height="1" fill="#0f0"/>"##;
        // What is in the shader, the reason, and what to put in its place.
        let cases: [(&str, &str, &[&str]); 20] = [
            (
                period,
                BAD_STRIPE,
                &[
                    r#"width="2" height="2" viewBox="0 0 1 2""#,
                    r#"width="1" height="65" viewBox="0 0 1 65""#,
                    r#"width="1" height="1" viewBox="0 0 1 1""#,
                    r#"width="1" height="2" viewBox="0 0 1 3""#,
                ],
            ),
            (
                stripe,
                BAD_STRIPE,
                &[
                    "",
                    r#"<rect width="1" height="0" fill="black"/>"#,
                    r#"<rect width="1" height="1" fill="white"/>"#,
                    r#"<rect width="1" height="1" fill="black" x="0"/>"#,
                    r#"<rect width="1" height="1" fill="black"><g/></rect>"#,
                    r#"<path width="1" height="1" fill="black"/>"#,
                    r#"<rect xmlns="x" width="1" height="1" fill="black"/>"#,
                ],
            ),
            (
                r#"<svg id="mask-0""#,
                BAD_ATLAS,
                &[r#"<svg/><svg id="mask-0""#],
            ),
            (
                first,
                BAD_TILE,
                &[
                    r#"id="mask-1" width="1" height="1" y="0""#,
                    r#"id="mask-0" width="01" height="1" y="0""#,
                    r#"id="mask-0" width="17" height="1" y="0""#,
                    r#"id="mask-0" width="1" height="7" y="0""#,
                    r#"id="mask-0" width="1" height="1" y="1""#,
                ],
            ),
            (
                white,
                BAD_CELL,
                &[
                    r##"<rect x="1" y="0" width="1" height="1" fill="#fff"/>"##,
                    r##"<rect x="-1" y="0" width="1" height="1" fill="#fff"/>"##,
                    r##"<rect x="0" y="0" width="1" height="1" fill="#ffe"/>"##,
                    r##"<rect x="0" y="0" width="1" height="1" fill="#ffff"/>"##,
                    r##"<rect x="0" y="0" width="1" height="1" fill="white"/>"##,
                    r##"<rect x="0" y="0" width="1" height="1" fill="#fff" rx="1"/>"##,
                    r##"<rect x="0" y="0" width="1" height="1" fill="#fff"><g/></rect>"##,
                    &white.repeat(2),
                ],
            ),
            (white, BLACK_TILE, &["", &white.replace("#fff", "#000")]),
            (second, BLACK_TILE, &[""]),
            (stripe, "mismatched tag", &["<rect>"]),
            (
                stripe,
                "duplicate attribute",
                &[r#"<rect width="1" width="1"/>"#],
            ),
            (
                stripe,
                "invalid markup",
                &[
                    "<rect width=1/>",
                    r#"<rect width="1"height="1"/>"#,
                    "&none;",
                    "<!-- a -- b -->",
                ],
            ),
            (stripe, "invalid text", &["]]>"]),
            (stripe, "invalid character", &["\u{1}", "<!-- \u{1} -->"]),
            ("</svg>\n*/", "no complete root element", &["\n*/"]),
            ("</svg>\n*/", "a second root element", &["</svg><svg/>\n*/"]),
            (
                "</svg>\n*/",
                "text outside the root element",
                &["</svg>x\n*/"],
            ),
            ("/* MIOS_SCANLINE_SVG", "no MIOS_SCANLINE_SVG", &["/* NONE"]),
            ("/* MIOS_MASK_SVG", "no MIOS_MASK_SVG", &["/* NONE"]),
            (
                CONSTANTS,
                "expected one // MIOS_SCANLINE_CONSTANTS",
                &["", &CONSTANTS.repeat(2)],
            ),
            (
                MASK_BEGIN,
                "expected one // MIOS_MASK_BEGIN",
                &["", &MASK_BEGIN.repeat(2)],
            ),
            (MASK_END, "no // MIOS_MASK_END", &[""]),
        ];
        for (from, why, changes) in cases {
            for to in changes {
                let Err(refusal) = compile(&with(from, to)) else {
                    panic!("accepted {to:?} in place of {from:?}; wanted: {why}");
                };
                assert!(refusal.contains(why), "{to}: {refusal}");
            }
        }
    }

    #[test]
    fn harmless_ways_to_write_the_same_drawing_change_nothing() {
        let plain = r#"<rect width="1" height="1" fill="black"/>"#;
        for same in [
            "<!-- a > b --> text <rect fill='black'\n\theight = '1' width=\"1\" ></rect >",
            r#"<rect xmlns="http://www.w3.org/2000/svg" width="1" height="1" fill="black"/>"#,
        ] {
            let shader = with(plain, same);
            assert_eq!(compile(&shader).as_ref(), Ok(&shader));
        }
    }
}
