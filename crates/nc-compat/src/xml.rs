//! Reading small XML requests, and writing XML.

use quick_xml::events::Event;
use quick_xml::name::{Namespace, ResolveResult};
use quick_xml::reader::NsReader;

/// An element of a parsed request.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Element {
    /// Namespace ('' = none).
    pub ns: String,
    pub name: String,
    /// Its own character data (not its children's).
    pub text: String,
    pub children: Vec<Element>,
}

impl Element {
    pub fn is(&self, ns: &str, name: &str) -> bool {
        self.ns == ns && self.name == name
    }

    pub fn child(&self, ns: &str, name: &str) -> Option<&Element> {
        self.children.iter().find(|c| c.is(ns, name))
    }
}

/// Why a request's XML is refused.
#[derive(Debug, PartialEq, Eq)]
pub struct BadXml;

/// Requests are a list of properties or a small query: more is no request
/// of theirs.
const MAX_DEPTH: usize = 32;
const MAX_ELEMENTS: usize = 2000;
/// Of a name, and of a namespace (which every answer to it repeats).
const MAX_NAME: usize = 200;
/// XML's own namespaces: no property is in them, nor may one be declared.
const RESERVED: [&str; 2] = [
    "http://www.w3.org/XML/1998/namespace",
    "http://www.w3.org/2000/xmlns/",
];

/// Parse a whole document. No DTDs: no entities but XML's own.
pub fn parse(text: &str) -> Result<Element, BadXml> {
    let mut reader = NsReader::from_str(text);
    let mut open: Vec<Element> = Vec::new();
    let mut root = None;
    let mut count = 0;
    loop {
        let (ns, event) = reader.read_resolved_event().map_err(|_| BadXml)?;
        let ns = match ns {
            ResolveResult::Bound(Namespace(n)) => n.to_string(),
            ResolveResult::Unbound => String::new(),
            ResolveResult::Unknown(_) => return Err(BadXml),
        };
        match event {
            Event::Start(ref e) | Event::Empty(ref e) => {
                count += 1;
                if root.is_some() || open.len() >= MAX_DEPTH || count > MAX_ELEMENTS {
                    return Err(BadXml);
                }
                let name = e.local_name().as_ref().to_string();
                if !is_name(&name) || !is_namespace(&ns) {
                    return Err(BadXml);
                }
                open.push(Element {
                    ns,
                    name,
                    ..Default::default()
                });
                if matches!(event, Event::Empty(_)) {
                    close(&mut open, &mut root)?;
                }
            }
            Event::End(_) => close(&mut open, &mut root)?,
            Event::Text(t) => add_text(&mut open, &t)?,
            Event::CData(t) => add_text(&mut open, &t)?,
            Event::GeneralRef(r) => {
                let c = match &*r {
                    "amp" => '&',
                    "lt" => '<',
                    "gt" => '>',
                    "quot" => '"',
                    "apos" => '\'',
                    _ => r.resolve_char_ref().ok().flatten().ok_or(BadXml)?,
                };
                add_text(&mut open, c.encode_utf8(&mut [0; 4]))?;
            }
            Event::DocType(_) => return Err(BadXml),
            Event::Decl(_) | Event::PI(_) | Event::Comment(_) => {}
            Event::Eof => break,
        }
    }
    if !open.is_empty() {
        return Err(BadXml);
    }
    root.ok_or(BadXml)
}

fn close(open: &mut Vec<Element>, root: &mut Option<Element>) -> Result<(), BadXml> {
    let done = open.pop().ok_or(BadXml)?;
    match open.last_mut() {
        Some(parent) => parent.children.push(done),
        None => *root = Some(done),
    }
    Ok(())
}

fn add_text(open: &mut [Element], text: &str) -> Result<(), BadXml> {
    match open.last_mut() {
        Some(e) => e.text.push_str(text),
        // (Only white space goes around the root.)
        None if text
            .trim_matches(['\u{FEFF}', ' ', '\t', '\r', '\n'])
            .is_empty() => {}
        None => return Err(BadXml),
    }
    Ok(())
}

/// Namespaces are addresses: none needs escaping (or grows by it).
fn is_namespace(s: &str) -> bool {
    s.len() <= MAX_NAME
        && !RESERVED.contains(&s)
        && s.bytes()
            .all(|b| b.is_ascii_graphic() && !b"\"'&<>".contains(&b))
}

/// A name that can be written back as is (the reader takes nearly anything).
fn is_name(s: &str) -> bool {
    s.len() <= MAX_NAME
        && s.starts_with(|c: char| c.is_alphabetic() || c == '_')
        && s.chars()
            .all(|c| c.is_alphanumeric() || matches!(c, '-' | '_' | '.'))
}

/// Append `s` as character data or an attribute value. Characters XML 1.0
/// can't hold at all (most control characters) become U+FFFD.
pub fn escape_into(out: &mut String, s: &str) {
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            '\r' => out.push_str("&#13;"),
            '\t' | '\n' => out.push(c),
            c if (c as u32) < 0x20 || matches!(c, '\u{FFFE}' | '\u{FFFF}') => out.push('\u{FFFD}'),
            c => out.push(c),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn escapes() {
        let mut s = String::new();
        escape_into(&mut s, "a&b<c>\"d'\r\n\t\u{1}\u{FFFF}é😀");
        assert_eq!(
            s,
            "a&amp;b&lt;c&gt;&quot;d&#39;&#13;\n\t\u{FFFD}\u{FFFD}é😀"
        );
        // And back.
        let e = parse(&format!("<a>{s}</a>")).unwrap();
        assert_eq!(e.text, "a&b<c>\"d'\r\n\t\u{FFFD}\u{FFFD}é😀");
    }

    #[test]
    fn parses() {
        let e = parse(
            "<?xml version=\"1.0\"?>\n<!-- c --><d:a xmlns:d=\"DAV:\" xmlns=\"x\"><b/><c>1&#x32;<![CDATA[<3]]></c></d:a>\n",
        )
        .unwrap();
        assert!(e.is("DAV:", "a"));
        assert_eq!(e.children.len(), 2);
        assert!(e.child("x", "b").is_some() && e.child("DAV:", "b").is_none());
        assert_eq!(e.child("x", "c").unwrap().text, "12<3");
    }

    #[test]
    fn refuses() {
        let deep = "<a>".repeat(40) + &"</a>".repeat(40);
        let long = format!("<a xmlns=\"{}\"/>", "x".repeat(300));
        let many = format!("<a>{}</a>", "<b/>".repeat(3000));
        for bad in [
            "",
            "x",
            "<a>",
            "</a>",
            "<a></b>",
            "<a/><b/>",
            "<a/>x",
            "<p:a/>",
            "<a>&nope;</a>",
            "<a>&#0;</a>",
            "<!DOCTYPE a [<!ENTITY x \"y\">]><a>&x;</a>",
            "<a\"b/>",
            "<1/>",
            &deep,
            &many,
            &long,
            "<xml:a/>",
            "<a xmlns='\"'/>",
            "<x:a xmlns:x=\"http://www.w3.org/2000/xmlns/\"/>",
        ] {
            assert_eq!(parse(bad), Err(BadXml), "{bad:.40}");
        }
    }
}
