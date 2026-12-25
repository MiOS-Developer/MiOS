// AI-hint: Reads QML sources as objects with properties, and finds surfaces that draw their own shape, colour or glass.
// AI-related: src/mios-rs/mios-tests/src/dock_and_shell_qml/design.rs, usr/share/mios/quickshell/GlassSurface.qml, usr/share/mios/quickshell/Search.qml
use super::re;

/// One QML object: its type, the property it sits `on`, its parent, and its own properties (name, value, first line).
pub struct Object {
    pub kind: String,
    pub on: String,
    pub up: Option<usize>,
    pub props: Vec<(String, String, usize)>,
}
impl Object {
    fn base(&self) -> &str {
        self.kind.rsplit('.').next().unwrap()
    }
    pub fn get(&self, name: &str) -> Option<&str> {
        self.props
            .iter()
            .find(|p| p.0 == name)
            .map(|p| p.1.as_str())
    }
}
/// The source without comments, and with braces and semicolons inside strings blanked.
pub fn qml_code(source: &str) -> String {
    let (mut out, mut quote, mut rest) = (String::new(), None, source.chars().peekable());
    while let Some(c) = rest.next() {
        let next = rest.peek().copied();
        match quote {
            Some(_) if c == '\\' => {
                rest.next();
                out.push_str("__");
            }
            Some(q) => {
                if c == q || (c == '\n' && q != '`') {
                    quote = None;
                }
                out.push(if "{};".contains(c) { '_' } else { c });
            }
            None if c == '/' && next == Some('/') => {
                while rest.next_if(|c| *c != '\n').is_some() {}
            }
            None if c == '/' && next == Some('*') => {
                let mut last = ' ';
                while let Some(c) = rest.next().filter(|c| (last, *c) != ('*', '/')) {
                    if c == '\n' {
                        out.push(c);
                    }
                    last = c;
                }
            }
            None => {
                if "\"'`".contains(c) {
                    quote = Some(c);
                }
                out.push(c);
            }
        }
    }
    out
}
/// Every object of a QML source, outer ones first. `anchors { fill: parent }` counts as `anchors.fill`.
pub fn qml_objects(code: &str) -> Vec<Object> {
    enum In {
        Object(usize),
        Group(String),
        Script,
    }
    let object = re(r#"^(?:[^?"(]*:)?[\[,\]\s]*([A-Z][\w.]*)(?:\s+on\s+([\w.]+))?$"#);
    let group = re(r"^[a-z][\w.]*$");
    let prop = re(
        r"^(?:(?:readonly|required|default)\s+)*(?:property\s+[\w<>.]+\s+)?([A-Za-z_][\w.]*)\s*:\s*(.*)$",
    );
    let (mut objects, mut stack): (Vec<Object>, Vec<(In, String)>) = Default::default();
    let (mut now, mut line, mut start) = (String::new(), 1, 1);
    for c in code.chars() {
        let owner = stack.iter().rev().find_map(|(place, _)| match place {
            In::Object(id) => Some(*id),
            _ => None,
        });
        let script = matches!(stack.last(), Some((In::Script, _)));
        if !script && "\n;}".contains(c) {
            let statement = std::mem::take(&mut now);
            if let (Some(id), Some(found)) = (owner, prop.captures(statement.trim())) {
                let name = match stack.last() {
                    Some((In::Group(group), _)) => format!("{group}.{}", &found[1]),
                    _ => found[1].into(),
                };
                objects[id]
                    .props
                    .push((name, found[2].trim().into(), start));
            }
        }
        match c {
            '{' if script => stack.push((In::Script, std::mem::take(&mut now) + "{")),
            '{' => {
                let before = std::mem::take(&mut now);
                if let Some(found) = object.captures(before.trim()) {
                    objects.push(Object {
                        kind: found[1].into(),
                        on: found.get(2).map_or("", |on| on.as_str()).into(),
                        up: owner,
                        props: Vec::new(),
                    });
                    stack.push((In::Object(objects.len() - 1), String::new()));
                } else if group.is_match(before.trim()) {
                    stack.push((In::Group(before.trim().into()), String::new()));
                } else {
                    stack.push((In::Script, before + "{"));
                }
            }
            '}' => {
                now = match stack.pop() {
                    Some((In::Script, before)) => before + &now + "}",
                    Some((_, before)) => before,
                    None => String::new(),
                }
            }
            '\n' => {
                line += 1;
                if script {
                    now.push(' ');
                }
            }
            ';' if !script => {}
            _ => {
                if !script && now.trim().is_empty() {
                    start = line;
                }
                now.push(c);
            }
        }
    }
    objects
}
/// The numbers written out in an expression, not part of a name or a colour.
pub fn literals(value: &str) -> Vec<f64> {
    re(r"[\w.#]+")
        .find_iter(value)
        .filter_map(|word| word.as_str().parse().ok())
        .collect()
}
pub fn hard_coded(value: &str) -> bool {
    !literals(value).is_empty()
        || re(r##"#[0-9a-fA-F]{3,8}\b|\bQt\.(?:rgba?|hs[lv]a?|lighter|darker|tint|alpha)\s*\(|"[A-Za-z]+""##).is_match(value)
}

/// What a surface decides for itself instead of taking it from Glass.
pub fn token_errors(name: &str, source: &str) -> Vec<String> {
    let shape = re(
        r"^(?:radius|height|implicitHeight|panelHeight|cardHeight|rowH|border\.width|spacing|rowSpacing|columnSpacing|(?:anchors\.)?margins|anchors\.(?:top|bottom|left|right)Margin|(?:top|bottom|left|right)?[pP]adding|Layout\.preferredHeight)$",
    );
    let effect =
        re(r"\b(?:DropShadow|MultiEffect|RectangularGlow|Glow\s*\{|shadowEnabled|layer\.effect)");
    let alpha = re(
        r"withAlpha\([^()]*,\s*(?:\d*\.\d+|[2-9])\s*\)|Qt\.rgba\([^)]*,\s*0?\.\d+\s*\)|Qt\.(?:darker|lighter)\(",
    );
    let code = qml_code(source);
    let (lines, raw): (Vec<&str>, Vec<&str>) = (code.lines().collect(), source.lines().collect());
    let mut found = Vec::new();
    for (place, line) in lines
        .iter()
        .enumerate()
        .filter(|(n, _)| !raw[*n].contains("design-exempt:"))
    {
        for (rule, what) in [
            (&effect, "a shadow or effect of its own"),
            (&alpha, "a literal alpha"),
        ] {
            if rule.is_match(line) {
                found.push((place + 1, what.to_string()));
            }
        }
    }
    for object in qml_objects(&code) {
        for (prop, value, line) in &object.props {
            // One property per line, as the tree is written; a small mark drawn on one line is not a surface.
            let (written, own) = (
                lines[line - 1].trim_start(),
                prop.rsplit('.').next().unwrap(),
            );
            let first = written.starts_with(prop.as_str())
                || written.starts_with(own) && !written.contains(prop.as_str());
            if !first || !shape.is_match(prop) || raw[line - 1].contains("design-exempt:") {
                continue;
            }
            let bare = value
                .trim_start_matches('-')
                .parse::<f64>()
                .is_ok_and(|n| n != 0.0);
            if bare || literals(value).iter().any(|n| ![0.0, 1.0, 2.0].contains(n)) {
                found.push((*line, format!("{prop}: {value} is written out")));
            }
            if prop == "radius" {
                if value.contains("theme.radius") || !re(r"Glass\.|adius|\.r\b").is_match(value) {
                    found.push((*line, format!("radius: {value} is no shared radius")));
                }
                if object.kind == "Rectangle" {
                    found.push((*line, "a rounded Rectangle instead of GlassSurface".into()));
                }
            }
        }
    }
    found.sort();
    found
        .iter()
        .map(|(line, what)| format!("{name}:{line}: {what}"))
        .collect()
}

const OWNED: &str =
    "radius|power|hairline|borderColor|border|specular|specularColor|rimColor|opacity|color";
/// The properties of the object `target` (id `ident`) that a state, transition, animation or Binding sets later.
pub fn set_later(objects: &[Object], target: usize, ident: &str) -> Vec<String> {
    let setter = re(r"^(?:\w+\.)?(?:PropertyChanges|PropertyAction|Binding|\w*Animation)$");
    let name = re(&format!(r"\b{ident}\b"));
    let mut out = Vec::new();
    for object in objects.iter().filter(|o| setter.is_match(&o.kind)) {
        let mut set = Vec::new();
        if !object.on.is_empty() && object.up == Some(target) {
            set.push(object.on.clone());
        }
        let aimed = object.on.is_empty()
            && object
                .props
                .iter()
                .any(|(n, v, _)| ["target", "targets"].contains(&n.as_str()) && name.is_match(v));
        for (prop, value, _) in &object.props {
            if let Some(own) = prop.strip_prefix(&format!("{ident}.")) {
                set.push(own.into());
            } else if aimed && ["property", "properties"].contains(&prop.as_str()) {
                set.extend(
                    re(r"[\w.]+")
                        .find_iter(value)
                        .map(|word| word.as_str().to_string()),
                );
            } else if aimed
                && object.base() == "PropertyChanges"
                && !["target", "explicit", "restoreEntryValues"].contains(&prop.as_str())
            {
                set.push(prop.clone());
            }
        }
        out.extend(set.iter().map(|prop| format!("{}: {prop}", object.kind)));
    }
    out
}
/// Children of `parent` that paint a layer of their own over the one glass; `skip` is the glass body itself.
pub fn own_layers(objects: &[Object], parent: usize, direct: bool, skip: usize) -> Vec<String> {
    let painter = re(
        r"^(?:Rectangle|Canvas|Image|BorderImage|AnimatedImage|ShaderEffect|MultiEffect|Shape|RectangularShadow)$",
    );
    let writing = re(r"^(?:Text|TextInput|TextEdit|TextField|TextArea|Label)$");
    let mut out = Vec::new();
    for (id, object) in objects
        .iter()
        .enumerate()
        .filter(|(id, o)| o.up == Some(parent) && *id != skip)
    {
        let (kind, glass) = (&object.kind, object.base() == "GlassSurface");
        let colours: Vec<_> = object
            .props
            .iter()
            .filter(|p| re("(?i)colou?r$").is_match(&p.0))
            .collect();
        let gradient = objects
            .iter()
            .any(|o| o.up == Some(id) && o.base() == "Gradient");
        let paints = painter.is_match(object.base())
            || !writing.is_match(object.base()) && (gradient || !colours.is_empty());
        let sized = |side: &str| {
            object
                .get(side)
                .is_some_and(|v| v.contains(&format!(".{side}")))
        };
        let fills = object.get("anchors.fill").is_some() || sized("width") && sized("height");
        let shaped = object
            .props
            .iter()
            .any(|p| p.0.to_lowercase().ends_with("radius"));
        let layer = !glass && paints && (shaped || fills);
        if layer {
            out.push(format!("a {kind} painted on the glass"));
        }
        if glass && fills {
            out.push("a second glass on the glass".into());
        }
        if layer || glass && fills || direct {
            let fixed = colours.iter().filter(|p| hard_coded(&p.1));
            out.extend(fixed.map(|p| format!("a fixed colour on the glass: {kind} {}", p.1)));
        }
        if !glass && !paints && fills {
            out.extend(own_layers(objects, id, false, skip));
        }
    }
    out
}
/// How Search differs from the one shared glass: its body is GlassSurface with the shared fill and capsule.
pub fn search_errors(source: &str) -> Vec<String> {
    const CAPSULE: &str = "Glass.capsule(width, Math.min(height, searchWindow.theme.searchRowHeight + 2 * Glass.panelPad))";
    let code = qml_code(source);
    let objects = qml_objects(&code);
    let body = objects
        .iter()
        .position(|o| o.up == Some(0) && o.get("anchors.fill") == Some("parent"));
    let Some(body) = body else {
        return vec!["no glass fills the window".into()];
    };
    let mut out = Vec::new();
    if re(r"\bcomponent\s+(?:GlassSurface|Glass)\s*:").is_match(&code) {
        out.push("a local GlassSurface".into());
    }
    if objects[body].kind != "GlassSurface" {
        out.push(format!("the body is a {}", objects[body].kind));
    }
    let owned = re(&format!(r"^(?:{OWNED})(?:\.|$)"));
    for (prop, value, _) in &objects[body].props {
        let shared =
            prop == "radius" && value == CAPSULE || prop == "color" && value == "Glass.fill";
        if owned.is_match(prop) && !shared {
            out.push(format!("the body sets {prop}: {value}"));
        }
    }
    if objects[body].get("color").is_none() {
        out.push("the body does not state its fill".into());
    }
    let id = objects[body].get("id").unwrap_or("-");
    let window = objects[0].get("id").unwrap_or("-");
    let aliases = re(&format!(
        r"\bproperty\s+alias\s+\w+\s*:\s*{id}\.(?:{OWNED})\b"
    ));
    out.extend(
        aliases
            .find_iter(&code)
            .map(|m| format!("handed out: {}", m.as_str())),
    );
    for (name, props) in [(id, OWNED), (window, "color")] {
        if re(&format!(r"\b{name}\.(?:{props})\b(?:\.\w+)?\s*=[^=]")).is_match(&code) {
            out.push(format!("{name} is changed by a script"));
        }
    }
    let first = |set: &String| {
        set.rsplit(": ")
            .next()
            .unwrap()
            .split('.')
            .next()
            .unwrap()
            .to_string()
    };
    let later = set_later(&objects, body, id)
        .into_iter()
        .filter(|set| owned.is_match(&first(set)));
    out.extend(later.map(|set| format!("{id} is changed by a {set}")));
    let later = set_later(&objects, 0, window)
        .into_iter()
        .filter(|set| first(set) == "color");
    out.extend(later.map(|set| format!("{window} is changed by a {set}")));
    out.extend(own_layers(&objects, body, true, body));
    out.extend(own_layers(&objects, 0, false, body));
    if let Some(tint) = objects[0].get("color").filter(|c| *c != "\"transparent\"") {
        out.push(format!("the window is tinted: {tint}"));
    }
    out
}
