// AI-hint: A small XML element tree for the Xbox tools: parse, search, edit, indent and write documents byte for byte as Python's ElementTree does.
// AI-related: usr/libexec/mios/win/xbox/answer.py, usr/libexec/mios/win/xbox/conform.py, usr/libexec/mios/win/xbox/worker.py, usr/libexec/mios/win/xbox/fetch.py
use quick_xml::{
    errors::{Error, IllFormedError, SyntaxError},
    escape::{unescape, EscapeError},
    events::Event,
    name::ResolveResult,
    NsReader,
};
use regex::Regex;
use std::{collections::HashMap, sync::LazyLock};

pub const TOOLS: &[mios_runtime::Tool] = &[];

const XML_NS: &str = "http://www.w3.org/XML/1998/namespace";
/// Writing and dropping a tree recurse, so a deeper document is refused instead of overflowing the stack.
const MAX_DEPTH: usize = 1000;
const SPACE: [char; 4] = [' ', '\t', '\r', '\n'];
/// Stands for a byte its encoding does not define; no document may hold it, so parsing refuses it in place.
const UNDEFINED: char = '\u{ffff}';
/// What windows-1252 puts at 0x80..=0x9f.
const CP1252: &str = "€\u{ffff}‚ƒ„…†‡ˆ‰Š‹Œ\u{ffff}Ž\u{ffff}\u{ffff}‘’“”•–—˜™š›œ\u{ffff}žŸ";

/// None only for a pattern that does not compile; then nothing matches and documents are refused.
type Pattern = LazyLock<Option<Regex>>;
fn pattern(text: &str) -> Option<Regex> {
    Regex::new(&text.replace("NAME", r"[_\p{L}][\w.\-·]*")).ok()
}
fn matches(pattern: &Pattern, text: &[u8]) -> bool {
    let text = String::from_utf8_lossy(text);
    pattern.as_ref().is_some_and(|p| p.is_match(&text))
}
static DECLARATION: Pattern = LazyLock::new(|| {
    pattern(
        r#"(?x-u)^<\?xml \s+version\s*=\s*(?:"1\.[0-9]+"|'1\.[0-9]+')
        (?:\s+encoding\s*=\s*(?:"([A-Za-z][\w.-]*)"|'([A-Za-z][\w.-]*)'))?
        (?:\s+standalone\s*=\s*(?:"(?:yes|no)"|'(?:yes|no)'))? \s*\?>"#,
    )
});
static START_TAG: Pattern = LazyLock::new(|| {
    pattern(r#"^NAME(:NAME)?([ \t\n]+NAME(:NAME)?[ \t\n]*=[ \t\n]*("[^<"]*"|'[^<']*'))*[ \t\n]*$"#)
});
static INSTRUCTION: Pattern = LazyLock::new(|| pattern(r"^NAME([ \t\n]|$)"));

/// Names are `{uri}local`, or plain without a namespace. No text and empty text are the same.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Element {
    pub tag: String,
    pub attrs: Vec<(String, String)>,
    pub text: String,
    pub tail: String,
    pub children: Vec<Element>,
}

impl Element {
    pub fn new(tag: &str, attrs: &[(&str, &str)]) -> Self {
        Element {
            tag: tag.into(),
            attrs: attrs
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect(),
            ..Default::default()
        }
    }

    /// Append a new child and return it.
    pub fn sub(&mut self, tag: &str, attrs: &[(&str, &str)]) -> &mut Element {
        let at = self.children.len();
        self.children.push(Element::new(tag, attrs));
        &mut self.children[at]
    }

    /// The tag without its namespace.
    pub fn local(&self) -> &str {
        self.tag.rsplit('}').next().unwrap_or_default()
    }

    pub fn get(&self, name: &str) -> Option<&str> {
        let attr = self.attrs.iter().find(|(key, _)| key == name)?;
        Some(&attr.1)
    }

    /// This element and everything below it, in document order.
    pub fn iter(&self) -> impl Iterator<Item = &Element> {
        let mut todo = vec![self];
        std::iter::from_fn(move || {
            let next = todo.pop()?;
            todo.extend(next.children.iter().rev());
            Some(next)
        })
    }

    pub fn iter_tag<'a>(&'a self, tag: &'a str) -> impl Iterator<Item = &'a Element> {
        self.iter().filter(move |e| e.tag == tag)
    }

    /// The paths `a`, `./a/b`, `.//a` and `.//a/b`; a namespace may hold slashes.
    pub fn findall(&self, path: &str) -> Vec<&Element> {
        let (deep, path) = match path.strip_prefix(".//") {
            Some(rest) => (true, rest),
            None => (false, path.strip_prefix("./").unwrap_or(path)),
        };
        let mut in_namespace = false;
        let mut steps = path.split(|c| {
            in_namespace = c == '{' || in_namespace && c != '}';
            c == '/' && !in_namespace
        });
        let first = steps.next().unwrap_or_default();
        let found = if deep {
            self.iter().skip(1).filter(|e| e.tag == first).collect()
        } else {
            self.children.iter().filter(|e| e.tag == first).collect()
        };
        steps.fold(found, |found: Vec<&Element>, step| {
            let children = found.into_iter().flat_map(|e| &e.children);
            children.filter(|e| e.tag == step).collect()
        })
    }

    pub fn find(&self, path: &str) -> Option<&Element> {
        self.findall(path).into_iter().next()
    }

    /// The first child with this tag.
    pub fn find_mut(&mut self, tag: &str) -> Option<&mut Element> {
        self.children.iter_mut().find(|e| e.tag == tag)
    }

    /// The text of the first match; None only when nothing matches.
    pub fn findtext(&self, path: &str) -> Option<&str> {
        self.find(path).map(|e| e.text.as_str())
    }

    /// Put each child on its own line, two spaces a level, where there is only white space now.
    pub fn indent(&mut self) {
        self.indent_from("\n");
    }

    fn indent_from(&mut self, outer: &str) {
        let blank = |text: &str| text.trim_matches(SPACE).is_empty();
        let inner = format!("{outer}  ");
        let Some(last) = self.children.len().checked_sub(1) else {
            return;
        };
        if blank(&self.text) {
            self.text.clone_from(&inner);
        }
        for (n, child) in self.children.iter_mut().enumerate() {
            child.indent_from(&inner);
            if blank(&child.tail) {
                child.tail = if n == last { outer } else { &inner }.into();
            }
        }
    }

    /// The document text, without a declaration. `registered` holds (namespace, prefix) pairs, an empty prefix
    /// being the default namespace; any other namespace is named ns0, ns1, ... by its order of appearance.
    pub fn to_text(&self, registered: &[(&str, &str)]) -> String {
        let mut spaces: HashMap<&str, String> = HashMap::new();
        for element in self.iter() {
            let names = std::iter::once(&element.tag).chain(element.attrs.iter().map(|a| &a.0));
            for uri in names.filter_map(|name| Some(name.strip_prefix('{')?.rsplit_once('}')?.0)) {
                if uri != XML_NS && !spaces.contains_key(uri) {
                    let known = registered.iter().find(|(known, _)| *known == uri);
                    let prefix = match known {
                        Some((_, prefix)) => prefix.to_string(),
                        None => format!("ns{}", spaces.len()),
                    };
                    spaces.insert(uri, prefix);
                }
            }
        }
        let mut declared: Vec<_> = spaces.iter().map(|(uri, p)| (p.as_str(), *uri)).collect();
        declared.sort_unstable();
        let mut out = String::new();
        self.write(&mut out, &spaces, &declared);
        out
    }

    /// Character data follows the last child, or opens the element when it has none yet.
    fn add_text(&mut self, data: &str) {
        match self.children.last_mut() {
            Some(child) => child.tail += data,
            None => self.text += data,
        }
    }

    fn write(&self, out: &mut String, spaces: &HashMap<&str, String>, declared: &[(&str, &str)]) {
        let name = |name: &str| match name.strip_prefix('{').and_then(|n| n.rsplit_once('}')) {
            Some((uri, local)) => match spaces.get(uri).map_or("xml", String::as_str) {
                "" => local.to_owned(),
                prefix => format!("{prefix}:{local}"),
            },
            None => name.to_owned(),
        };
        let tag = name(&self.tag);
        *out += &format!("<{tag}");
        for (prefix, uri) in declared {
            let colon = if prefix.is_empty() { "" } else { ":" };
            *out += &format!(" xmlns{colon}{prefix}=\"{}\"", escape_attr(uri));
        }
        for (key, value) in &self.attrs {
            *out += &format!(" {}=\"{}\"", name(key), escape_attr(value));
        }
        if self.text.is_empty() && self.children.is_empty() {
            *out += " />";
        } else {
            *out += ">";
            *out += &escape_text(&self.text);
            for child in &self.children {
                child.write(out, spaces, &[]);
            }
            *out += &format!("</{tag}>");
        }
        *out += &escape_text(&self.tail);
    }
}

fn escape_text(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

fn escape_attr(text: &str) -> String {
    escape_text(text)
        .replace('"', "&quot;")
        .replace('\r', "&#13;")
        .replace('\n', "&#10;")
        .replace('\t', "&#09;")
}

const MALFORMED: &str = "not well-formed (invalid token)";

/// `what` with the line and column of a byte offset, the way the callers' findings quote it.
fn at(text: &str, offset: usize, what: &str) -> String {
    let before = text.get(..offset).unwrap_or(text);
    let line = before.matches('\n').count() + 1;
    let column = before.chars().rev().take_while(|c| *c != '\n').count();
    format!("{what}: line {line}, column {column}")
}

/// The document as text with its line ends normalized: UTF-8 or UTF-16 by its first bytes, else as it declares.
fn decode(data: &[u8]) -> Result<String, String> {
    let wide = |unit: fn([u8; 2]) -> u16| {
        let units: Vec<u16> = data
            .chunks(2)
            .map(|c| unit([c[0], *c.get(1).unwrap_or(&0)]))
            .collect();
        String::from_utf16(&units).map_err(|_| at("", 0, MALFORMED))
    };
    let utf16 = matches!(
        data,
        [0xff, 0xfe, ..] | [b'<', 0, ..] | [0xfe, 0xff, ..] | [0, b'<', ..]
    );
    let text = match data {
        [0xff, 0xfe, ..] | [b'<', 0, ..] => wide(u16::from_le_bytes)?,
        [0xfe, 0xff, ..] | [0, b'<', ..] => wide(u16::from_be_bytes)?,
        _ => String::from_utf8_lossy(data).into_owned(),
    };
    let text = text.strip_prefix('\u{feff}').unwrap_or(&text);
    let declared = DECLARATION
        .as_ref()
        .and_then(|p| p.captures(text))
        .and_then(|c| c.get(1).or(c.get(2)));
    let encoding = declared.map_or(String::new(), |m| m.as_str().to_lowercase());
    let single = |high: fn(u8) -> char| {
        let bytes = data.strip_prefix(b"\xef\xbb\xbf").unwrap_or(data);
        bytes.iter().map(|b| high(*b)).collect::<String>()
    };
    let text = match encoding.as_str() {
        "utf-16" | "" if utf16 => text.to_owned(),
        "utf-16" | "utf-8" | "utf8" if utf16 || encoding == "utf-16" => {
            let offset = declared.map_or(0, |m| m.start());
            let what = "encoding specified in XML declaration is incorrect";
            return Err(at(text, offset, what));
        }
        "" | "utf-8" | "utf8" => match std::str::from_utf8(data) {
            Ok(_) => text.to_owned(),
            Err(e) => {
                return Err(at(
                    &String::from_utf8_lossy(data),
                    e.valid_up_to(),
                    MALFORMED,
                ))
            }
        },
        "us-ascii" | "ascii" => single(|b| if b < 0x80 { char::from(b) } else { UNDEFINED }),
        "iso-8859-1" | "latin-1" | "latin1" => single(char::from),
        "windows-1252" | "cp1252" => single(|b| match b {
            0x80..=0x9f => CP1252
                .chars()
                .nth(usize::from(b - 0x80))
                .unwrap_or(UNDEFINED),
            _ => char::from(b),
        }),
        other => return Err(format!("unknown encoding: {other}")),
    };
    Ok(text.replace("\r\n", "\n").replace('\r', "\n"))
}

/// Read a document. Entities a DOCTYPE defines are never expanded: a reference to one is an error.
pub fn parse(data: &[u8]) -> Result<Element, String> {
    let text = decode(data)?;
    let is_char = |c: char| matches!(c, '\t' | '\n' | '\r' | ' '..='\u{fffd}' | '\u{10000}'..);
    if let Some((offset, _)) = text.char_indices().find(|(_, c)| !is_char(*c)) {
        return Err(at(&text, offset, MALFORMED));
    }
    let resolve = |raw: &str, start: usize| match unescape(raw) {
        Ok(done) if done.chars().all(is_char) => Ok(done.into_owned()),
        Err(EscapeError::UnrecognizedEntity(range, name)) => {
            let what = format!("undefined entity &{name};");
            Err(at(&text, start + range.start.saturating_sub(1), &what))
        }
        Err(EscapeError::UnterminatedEntity(range)) => {
            Err(at(&text, start + range.start, MALFORMED))
        }
        _ => Err(at(&text, start, "reference to invalid character number")),
    };
    let mut reader = NsReader::from_str(&text);
    reader.config_mut().expand_empty_elements = true;
    reader.config_mut().check_comments = true;
    let mut open: Vec<Element> = Vec::new();
    let mut root: Option<Element> = None;
    let mut doctype = false;
    loop {
        let start = reader.buffer_position() as usize;
        let fail = |what: &str| Err(at(&text, start, what));
        let event = match reader.read_event() {
            Ok(event) => event,
            Err(Error::IllFormed(IllFormedError::MismatchedEndTag { .. })) => {
                return Err(at(&text, start + 2, "mismatched tag"))
            }
            Err(Error::Syntax(SyntaxError::UnclosedCData)) => {
                return Err(at(&text, text.len(), "unclosed CDATA section"))
            }
            Err(Error::Syntax(SyntaxError::InvalidBangMarkup)) => return fail(MALFORMED),
            Err(Error::Syntax(_)) => return fail("unclosed token"),
            Err(Error::Namespace(_)) => return fail("reserved prefix"),
            Err(_) if root.is_some() => return fail("junk after document element"),
            Err(_) => return fail(MALFORMED),
        };
        let outside = if root.is_some() {
            "junk after document element"
        } else {
            MALFORMED
        };
        match event {
            Event::Start(tag) => {
                if root.is_some() {
                    return fail(outside);
                }
                if open.len() == MAX_DEPTH {
                    return fail("elements nested too deeply");
                }
                let value = |raw: &[u8]| {
                    let raw = String::from_utf8_lossy(raw).replace(['\n', '\t'], " ");
                    resolve(&raw, start)
                };
                let name = |space: ResolveResult, local: &[u8]| {
                    let local = String::from_utf8_lossy(local);
                    match space {
                        ResolveResult::Bound(uri) => {
                            let uri = value(uri.0)?;
                            Ok(format!("{{{uri}}}{local}"))
                        }
                        ResolveResult::Unbound => Ok(local.into_owned()),
                        ResolveResult::Unknown(_) => Err(at(&text, start, "unbound prefix")),
                    }
                };
                if !matches(&START_TAG, &tag) {
                    return fail(MALFORMED);
                }
                let (space, local) = reader.resolve_element(tag.name());
                let mut element = Element::new(&name(space, local.as_ref())?, &[]);
                for attr in tag.attributes() {
                    let Ok(attr) = attr else {
                        return fail("duplicate attribute");
                    };
                    if attr.key.as_namespace_binding().is_some() {
                        if attr.key.prefix().is_some() && attr.value.is_empty() {
                            return fail("must not undeclare prefix");
                        }
                        value(&attr.value)?;
                        continue;
                    }
                    let (space, local) = reader.resolve_attribute(attr.key);
                    let key = name(space, local.as_ref())?;
                    if element.get(&key).is_some() {
                        return fail("duplicate attribute");
                    }

                    element.attrs.push((key, value(&attr.value)?));
                }
                open.push(element);
            }
            Event::End(_) => {
                let done = open.pop();
                match (open.last_mut(), done) {
                    (Some(parent), Some(done)) => parent.children.push(done),
                    (_, done) => root = done,
                }
            }
            Event::Text(raw) => {
                let raw = String::from_utf8_lossy(&raw);
                if open.is_empty() && !raw.trim_matches(SPACE).is_empty() {
                    return fail(outside);
                }
                if let Some(offset) = raw.find("]]>") {
                    return Err(at(&text, start + offset, MALFORMED));
                }
                let data = resolve(&raw, start)?;
                if let Some(parent) = open.last_mut() {
                    parent.add_text(&data);
                }
            }
            Event::CData(raw) => match open.last_mut() {
                Some(parent) => parent.add_text(&String::from_utf8_lossy(&raw)),
                None => return fail(outside),
            },
            Event::Decl(_) => {
                if start != 0 {
                    return fail("XML or text declaration not at start of entity");
                }
                if !matches(&DECLARATION, text.as_bytes()) {
                    return fail("XML declaration not well-formed");
                }
            }
            Event::PI(raw) => {
                if !matches(&INSTRUCTION, &raw) || raw.target().eq_ignore_ascii_case(b"xml") {
                    return fail(MALFORMED);
                }
            }
            Event::DocType(_) if doctype || !open.is_empty() || root.is_some() => {
                return fail(outside)
            }
            Event::DocType(_) => doctype = true,
            Event::Comment(_) | Event::Empty(_) => {}
            Event::Eof => break,
        }
    }
    match root {
        Some(root) => Ok(root),
        None => Err(at(&text, text.len(), "no element found")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const UNS: &str = "urn:schemas-microsoft-com:unattend";
    const WCM: &str = "http://schemas.microsoft.com/WMIConfig/2002/State";

    #[test]
    fn writes_an_answer_file_and_reads_it_back() {
        let ns = |tag: &str| format!("{{{UNS}}}{tag}");
        let mut root = Element::new(&ns("unattend"), &[]);
        let settings = root.sub(&ns("settings"), &[("pass", "oobeSystem")]);
        let action = format!("{{{WCM}}}action");
        let account = settings.sub(&ns("LocalAccount"), &[(&action, "add")]);
        account.sub(&ns("Name"), &[]).text = "A&B <\"q\">\r\n".into();
        account.sub(&ns("Group"), &[("x", "a\"b\tc\n>")]);
        root.indent();
        let text = root.to_text(&[(UNS, ""), (WCM, "wcm")]);
        assert_eq!(
            text,
            "<unattend xmlns=\"urn:schemas-microsoft-com:unattend\" xmlns:wcm=\"http://schemas.microsoft.com/WMIConfig/2002/State\">\n  <settings pass=\"oobeSystem\">\n    <LocalAccount wcm:action=\"add\">\n      <Name>A&amp;B &lt;\"q\"&gt;\r\n</Name>\n      <Group x=\"a&quot;b&#09;c&#10;&gt;\" />\n    </LocalAccount>\n  </settings>\n</unattend>"
        );
        let read = parse(text.as_bytes()).unwrap();
        let tag = ns("LocalAccount");
        let account = read.iter_tag(&tag).next().unwrap();
        assert_eq!(account.local(), "LocalAccount");
        assert_eq!(account.get(&action), Some("add"));
        assert_eq!(account.findtext(&ns("Name")), Some("A&B <\"q\">\n"));
        assert_eq!(account.findtext(&ns("Group")), Some(""));
        assert_eq!(account.findtext("Name"), None);
        let path = format!("./{0}/{1}", ns("settings"), ns("LocalAccount"));
        assert_eq!(read.find(&path), Some(account));
    }

    #[test]
    fn edits_a_domain() {
        let mut dom = parse(
            b"<domain type='kvm' xmlns:qemu='http://libvirt.org/schemas/domain/qemu/1.0'>
  <name>base</name><uuid>1</uuid>
  <cpu mode='host-passthrough'><topology sockets='1'/></cpu>
  <os><nvram template='/t.fd'>/v.fd</nvram><boot dev='cdrom'/></os>
  <devices><disk type='file'><source file='/d.qcow2'/></disk><!-- gpu --><hostdev/><interface><address/><mac address='52:54'/></interface></devices>
  <qemu:commandline><qemu:arg value='-x'/></qemu:commandline>
</domain>",
        )
        .unwrap();
        assert_eq!(dom.findall(".//hostdev").len(), 1);
        assert_eq!(dom.findall("hostdev").len(), 0);
        assert_eq!(dom.findall(".//devices/disk").len(), 1);
        let topology = dom.find("./cpu/topology").unwrap();
        assert_eq!(topology.get("sockets"), Some("1"));
        dom.children.retain(|e| e.tag != "uuid");
        dom.find_mut("name").unwrap().text = "worker".into();
        let os = dom.find_mut("os").unwrap();
        os.find_mut("nvram").unwrap().attrs.clear();
        os.children.retain(|e| e.tag != "boot");
        os.sub("boot", &[("dev", "hd")]);
        let devices = dom.find_mut("devices").unwrap();
        devices.children.retain(|e| e.tag == "interface");
        devices.children[0].children.remove(0);
        dom.indent();
        assert_eq!(
            dom.to_text(&[]),
            r#"<domain xmlns:ns0="http://libvirt.org/schemas/domain/qemu/1.0" type="kvm">
  <name>worker</name>
  <cpu mode="host-passthrough">
    <topology sockets="1" />
  </cpu>
  <os>
    <nvram>/v.fd</nvram>
    <boot dev="hd" />
  </os>
  <devices>
    <interface>
      <mac address="52:54" />
    </interface>
  </devices>
  <ns0:commandline>
    <ns0:arg value="-x" />
  </ns0:commandline>
</domain>"#
        );
    }

    #[test]
    fn character_data_and_encodings() {
        let text = |data: &[u8]| parse(data).map(|root| root.to_text(&[]));
        let ok = |s: &str| Ok(s.to_owned());
        assert_eq!(
            text(b"<a>t<![CDATA[<x>&amp;\r\n]]>u<!-- c -->v<b/>w<?pi z?>q</a>"),
            ok("<a>t&lt;x&gt;&amp;amp;\nuv<b />wq</a>")
        );
        assert_eq!(
            text(b"<a x=\"&#10;&#13;&#9; \n\t&lt;&quot;&apos;\" xml:lang='en'/>"),
            ok("<a x=\"&#10;&#13;&#09;   &lt;&quot;'\" xml:lang=\"en\" />")
        );
        let accent = ok("<a>é</a>");
        assert_eq!(text("\u{feff}<a>é</a>".as_bytes()), accent);
        let wide: Vec<u8> = "\u{feff}<?xml version=\"1.0\" encoding=\"utf-16\"?><a>é</a>"
            .encode_utf16()
            .flat_map(u16::to_le_bytes)
            .collect();
        assert_eq!(text(&wide), accent);
        let single = b"<?xml version=\"1.0\" encoding=\"windows-1252\"?><a>\x80\xe9</a>";
        assert_eq!(text(single), ok("<a>€é</a>"));
        let marked = b"\xef\xbb\xbf<?xml version=\"1.0\" encoding=\"iso-8859-1\"?><a>\xe9</a>";
        assert_eq!(text(marked), accent);
        for data in [
            b"<?xml version=\"1.0\" encoding=\"windows-1252\"?><a>\x81</a>".as_slice(),
            b"<?xml version=\"1.0\" encoding=\"us-ascii\"?><a>\xc3\xa9</a>",
        ] {
            assert!(text(data).unwrap_err().starts_with(MALFORMED));
        }
    }

    #[test]
    fn refuses_what_is_not_well_formed() {
        for (data, error) in [
            ("", "no element found: line 1, column 0"),
            ("<a><b>", "no element found: line 1, column 6"),
            ("<a>\n  <b></c>\n</a>", "mismatched tag: line 2, column 7"),
            ("<a/><b/>", "junk after document element: line 1, column 4"),
            (
                "<a>\u{1}</a>",
                "not well-formed (invalid token): line 1, column 3",
            ),
            (
                "<a>&#1;</a>",
                "reference to invalid character number: line 1, column 3",
            ),
            ("<p:a/>", "unbound prefix: line 1, column 0"),
            ("<a><!-- x", "unclosed token: line 1, column 3"),
            (
                " <?xml version=\"1.0\"?><a/>",
                "XML or text declaration not at start of entity: line 1, column 1",
            ),
        ] {
            assert_eq!(parse(data.as_bytes()), Err(error.to_owned()), "{data}");
        }
        for data in [
            "<a x=1/>",
            "<a x='1'y='2'/>",
            "<a x='1' x='2'/>",
            "<a x='<'/>",
            "<a>]]></a>",
            "<a>\r& b</a>",
        ] {
            assert!(parse(data.as_bytes()).is_err(), "{data}");
        }
        assert!(parse(b"<a>\xe9</a>").is_err());
        assert!(parse("<a>".repeat(100_000).as_bytes()).is_err());
    }

    #[test]
    fn never_expands_a_defined_entity() {
        let doc = |body: &str| {
            let head = r#"<!DOCTYPE a [<!ENTITY l "lol"><!ENTITY m "&l;&l;"><!ENTITY f SYSTEM "file:///etc/hostname">]>"#;
            parse(format!("{head}<a>{body}</a>").as_bytes())
        };
        assert_eq!(doc("x").unwrap().text, "x");
        assert!(doc("&m;")
            .unwrap_err()
            .starts_with("undefined entity &m;: line 1"));
        assert!(doc("&f;")
            .unwrap_err()
            .starts_with("undefined entity &f;: line 1"));
    }
}
