//! WebDAV: what a PROPFIND asks for, and the multistatus that answers.

use chrono::{DateTime, Utc};
use percent_encoding::{AsciiSet, NON_ALPHANUMERIC, utf8_percent_encode};

use crate::xml::{self, BadXml, escape_into};

pub const DAV: &str = "DAV:";
pub const OC: &str = "http://owncloud.org/ns";
pub const NC: &str = "http://nextcloud.org/ns";

/// The most properties asked for at once (the apps ask for about 40): the
/// answer has every one of them for every item.
const MAX_PROPS: usize = 200;

/// A property's namespace and name.
pub type Name = (String, String);

/// What a PROPFIND asks for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PropFind {
    /// Everything there is (`allprop`, or no body at all).
    All,
    /// Just the names of what there is.
    Names,
    Props(Vec<Name>),
}

impl PropFind {
    pub fn parse(body: &str) -> Result<Self, BadXml> {
        if body.trim().is_empty() {
            return Ok(PropFind::All);
        }
        let root = xml::parse(body)?;
        if !root.is(DAV, "propfind") {
            return Err(BadXml);
        }
        if let Some(prop) = root.child(DAV, "prop") {
            return PropFind::props(prop);
        }
        if root.child(DAV, "propname").is_some() {
            return Ok(PropFind::Names);
        }
        root.child(DAV, "allprop").ok_or(BadXml)?;
        Ok(PropFind::All)
    }

    /// The properties a `prop` element lists.
    pub fn props(prop: &xml::Element) -> Result<Self, BadXml> {
        let mut names: Vec<Name> = Vec::new();
        for c in &prop.children {
            let n = (c.ns.clone(), c.name.clone());
            if !names.contains(&n) {
                names.push(n);
            }
            if names.len() > MAX_PROPS {
                return Err(BadXml);
            }
        }
        Ok(PropFind::Props(names))
    }
}

/// What a PROPPATCH changes, in its order: a property, and its new value
/// (`None`: removed).
pub fn parse_patch(body: &str) -> Result<Vec<(Name, Option<String>)>, BadXml> {
    let root = xml::parse(body)?;
    if !root.is(DAV, "propertyupdate") {
        return Err(BadXml);
    }
    let mut l = Vec::new();
    for c in &root.children {
        let set = c.is(DAV, "set");
        if !set && !c.is(DAV, "remove") {
            return Err(BadXml);
        }
        for p in &c.child(DAV, "prop").ok_or(BadXml)?.children {
            l.push(((p.ns.clone(), p.name.clone()), set.then(|| p.text.clone())));
        }
    }
    if l.is_empty() || l.len() > MAX_PROPS {
        return Err(BadXml);
    }
    Ok(l)
}

/// The whole answer to a PROPPATCH of `href`: how it went for each property.
pub fn patched(href: &str, went: &[(Name, &str)]) -> String {
    let mut out = start();
    out.push_str("<d:response><d:href>");
    escape_into(&mut out, href);
    out.push_str("</d:href>");
    for ((ns, name), status) in went {
        let mut p = String::new();
        element(&mut p, ns, name, None);
        propstat(&mut out, &p, status);
    }
    out.push_str("</d:response>");
    out.push_str(END);
    out
}

/// A property's value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Value {
    Text(String),
    /// `<d:collection/>`: a folder's resource type.
    Collection,
}

impl From<&str> for Value {
    fn from(s: &str) -> Self {
        Value::Text(s.into())
    }
}

impl From<String> for Value {
    fn from(s: String) -> Self {
        Value::Text(s)
    }
}

impl From<i64> for Value {
    fn from(n: i64) -> Self {
        Value::Text(n.to_string())
    }
}

/// A property an item has.
pub type Prop = (&'static str, &'static str, Value);

/// The start of a 207 body; one `response` per item follows, then `END`.
/// (In parts, so that a long listing is never in memory whole.)
pub fn start() -> String {
    format!(
        "<?xml version=\"1.0\"?>\n<d:multistatus xmlns:d=\"{DAV}\" xmlns:oc=\"{OC}\" xmlns:nc=\"{NC}\">"
    )
}

pub const END: &str = "</d:multistatus>\n";

/// Append what an item at `href` (already percent-encoded) that has `has`
/// answers.
pub fn response(out: &mut String, href: &str, ask: &PropFind, has: &[Prop]) {
    out.push_str("<d:response><d:href>");
    escape_into(out, href);
    out.push_str("</d:href>");
    let mut found = String::new();
    let mut missing = String::new();
    match ask {
        PropFind::All => has
            .iter()
            .for_each(|(ns, n, v)| element(&mut found, ns, n, Some(v))),
        PropFind::Names => has
            .iter()
            .for_each(|(ns, n, _)| element(&mut found, ns, n, None)),
        PropFind::Props(names) => {
            for (ns, n) in names {
                match has.iter().find(|h| h.0 == ns && h.1 == n) {
                    Some((_, _, v)) => element(&mut found, ns, n, Some(v)),
                    None => element(&mut missing, ns, n, None),
                }
            }
        }
    }
    // (A response needs at least one propstat.)
    if !found.is_empty() || missing.is_empty() {
        propstat(out, &found, "200 OK");
    }
    if !missing.is_empty() {
        propstat(out, &missing, "404 Not Found");
    }
    out.push_str("</d:response>");
}

fn propstat(out: &mut String, props: &str, status: &str) {
    out.push_str("<d:propstat><d:prop>");
    out.push_str(props);
    out.push_str("</d:prop><d:status>HTTP/1.1 ");
    out.push_str(status);
    out.push_str("</d:status></d:propstat>");
}

fn element(out: &mut String, ns: &str, name: &str, value: Option<&Value>) {
    let prefix = match ns {
        DAV => "d:",
        OC => "oc:",
        NC => "nc:",
        _ => "",
    };
    out.push('<');
    out.push_str(prefix);
    out.push_str(name);
    if prefix.is_empty() {
        out.push_str(" xmlns=\"");
        escape_into(out, ns);
        out.push('"');
    }
    match value {
        None => return out.push_str("/>"),
        Some(Value::Text(t)) if t.is_empty() => return out.push_str("/>"),
        Some(Value::Text(t)) => {
            out.push('>');
            escape_into(out, t);
        }
        Some(Value::Collection) => out.push_str("><d:collection/>"),
    }
    out.push_str("</");
    out.push_str(prefix);
    out.push_str(name);
    out.push('>');
}

/// An error's body. `kind` is a word of ours, `message` is for people.
pub fn error(kind: &str, message: &str) -> String {
    let mut out = format!(
        "<?xml version=\"1.0\"?>\n<d:error xmlns:d=\"{DAV}\" xmlns:s=\"http://sabredav.org/ns\"><s:exception>{kind}</s:exception><s:message>"
    );
    escape_into(&mut out, message);
    out.push_str("</s:message></d:error>\n");
    out
}

/// What goes into an address as is: unreserved characters and `/`.
const PATH: &AsciiSet = &NON_ALPHANUMERIC
    .remove(b'-')
    .remove(b'_')
    .remove(b'.')
    .remove(b'~')
    .remove(b'/');

/// Append a path, percent-encoded.
pub fn encode_path_into(out: &mut String, path: &str) {
    out.extend(utf8_percent_encode(path, PATH));
}

/// `getlastmodified`'s form (RFC 1123).
pub fn http_date(t: DateTime<Utc>) -> String {
    t.format("%a, %d %b %Y %H:%M:%S GMT").to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(l: &[(&str, &str)]) -> PropFind {
        PropFind::Props(
            l.iter()
                .map(|(a, b)| (a.to_string(), b.to_string()))
                .collect(),
        )
    }

    #[test]
    fn propfinds() {
        assert_eq!(PropFind::parse(" \n"), Ok(PropFind::All));
        let p = |inner: &str| {
            PropFind::parse(&format!(
                "<?xml version=\"1.0\"?><d:propfind xmlns:d=\"DAV:\" xmlns:oc=\"{OC}\">{inner}</d:propfind>"
            ))
        };
        assert_eq!(p("<d:allprop/>"), Ok(PropFind::All));
        assert_eq!(p("<d:propname/>"), Ok(PropFind::Names));
        assert_eq!(
            p("<d:prop><d:getetag/><oc:id/><d:getetag/></d:prop>"),
            Ok(names(&[(DAV, "getetag"), (OC, "id")]))
        );
        assert_eq!(p(""), Err(BadXml));
        let many: String = (0..=MAX_PROPS).map(|i| format!("<d:p{i}/>")).collect();
        assert_eq!(p(&format!("<d:prop>{many}</d:prop>")), Err(BadXml));
        assert_eq!(PropFind::parse("<propfind/>"), Err(BadXml));
        assert_eq!(PropFind::parse("{}"), Err(BadXml));
    }

    #[test]
    fn multistatus() {
        let has: Vec<Prop> = vec![
            (DAV, "resourcetype", Value::Collection),
            (DAV, "displayname", "a<b".into()),
            (OC, "size", 3.into()),
            (OC, "share-types", String::new().into()),
        ];
        let one = |ask: &PropFind| {
            let mut text = start();
            response(&mut text, "/x%20y/", ask, &has);
            text.push_str(END);
            crate::xml::parse(&text).unwrap();
            let body = text.split_once("<d:response>").unwrap().1;
            body.strip_suffix("</d:response></d:multistatus>\n")
                .unwrap()
                .to_string()
        };
        assert_eq!(
            one(&PropFind::All),
            "<d:href>/x%20y/</d:href><d:propstat><d:prop><d:resourcetype><d:collection/></d:resourcetype>\
             <d:displayname>a&lt;b</d:displayname><oc:size>3</oc:size><oc:share-types/></d:prop>\
             <d:status>HTTP/1.1 200 OK</d:status></d:propstat>"
        );
        assert!(one(&PropFind::Names).contains("<d:prop><d:resourcetype/><d:displayname/>"));
        assert_eq!(
            one(&names(&[
                (OC, "size"),
                ("a:b", "z"),
                ("", "y"),
                (NC, "note")
            ])),
            "<d:href>/x%20y/</d:href><d:propstat><d:prop><oc:size>3</oc:size></d:prop>\
             <d:status>HTTP/1.1 200 OK</d:status></d:propstat>\
             <d:propstat><d:prop><z xmlns=\"a:b\"/><y xmlns=\"\"/><nc:note/></d:prop>\
             <d:status>HTTP/1.1 404 Not Found</d:status></d:propstat>"
        );
        assert!(!one(&names(&[(NC, "note")])).contains("200 OK"));
        assert!(one(&names(&[])).contains("<d:prop></d:prop>"));
    }

    #[test]
    fn patches() {
        let p = |inner: &str| {
            parse_patch(&format!(
                "<d:propertyupdate xmlns:d=\"DAV:\" xmlns:oc=\"{OC}\">{inner}</d:propertyupdate>"
            ))
        };
        let fav = (OC.to_string(), "favorite".to_string());
        assert_eq!(
            p(
                "<d:set><d:prop><oc:favorite>1</oc:favorite></d:prop></d:set>\
               <d:remove><d:prop><oc:favorite/></d:prop></d:remove>"
            ),
            Ok(vec![(fav.clone(), Some("1".into())), (fav.clone(), None)])
        );
        let many = format!("<d:set><d:prop>{}</d:prop></d:set>", "<d:a/>".repeat(201));
        for bad in ["", "<d:set/>", "<d:x/>", &many] {
            assert_eq!(p(bad), Err(BadXml), "{bad:.40}");
        }
        assert_eq!(parse_patch("<x/>"), Err(BadXml));
        assert!(patched("/a&b", &[(fav, "200 OK")]).ends_with(
            "<d:response><d:href>/a&amp;b</d:href><d:propstat><d:prop><oc:favorite/></d:prop>\
             <d:status>HTTP/1.1 200 OK</d:status></d:propstat></d:response></d:multistatus>\n"
        ));
    }

    #[test]
    fn forms() {
        let mut s = String::new();
        encode_path_into(&mut s, "a b/ü%&#?+;😀~x.y-z_");
        assert_eq!(s, "a%20b/%C3%BC%25%26%23%3F%2B%3B%F0%9F%98%80~x.y-z_");
        let t = DateTime::from_timestamp(784111777, 0).unwrap();
        assert_eq!(http_date(t), "Sun, 06 Nov 1994 08:49:37 GMT");
        let e = crate::xml::parse(&error("NotFound", "no <x>")).unwrap();
        assert_eq!(e.children[1].text, "no <x>");
    }
}
