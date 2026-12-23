//! WebDAV SEARCH (`basicsearch`, RFC 5323) and the favorites REPORT.

use crate::dav::{DAV, NC, OC, PropFind};
use crate::xml::{self, BadXml, Element};

/// The most conditions, and things to sort by (the apps have about 10): each
/// is asked of every file.
const MAX_CONDITIONS: usize = 50;

/// A property a search can ask about.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Field {
    Name,
    Type,
    Modified,
    Size,
    Id,
    Favorite,
    Owner,
    /// One no item has: nothing compares to it.
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Op {
    Eq,
    Lt,
    Lte,
    Gt,
    Gte,
    /// With `%` and `_`.
    Like,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Filter {
    And(Vec<Filter>),
    Or(Vec<Filter>),
    Not(Box<Filter>),
    Is(Op, Field, String),
    Folder,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Search {
    pub select: PropFind,
    /// An address, or its part from `/files/` on; percent-encoded.
    pub scope: String,
    /// All below, not just what is in the folder.
    pub deep: bool,
    pub filter: Option<Filter>,
    /// By what, and whether descending.
    pub order: Vec<(Field, bool)>,
    pub limit: Option<i64>,
    pub offset: i64,
}

impl Search {
    pub fn parse(body: &str) -> Result<Self, BadXml> {
        let root = xml::parse(body)?;
        if !root.is(DAV, "searchrequest") {
            return Err(BadXml);
        }
        let s = root.child(DAV, "basicsearch").ok_or(BadXml)?;
        let select = s.child(DAV, "select").ok_or(BadXml)?;
        let select = match select.child(DAV, "prop") {
            Some(p) => PropFind::props(p)?,
            None => PropFind::All,
        };
        let from = s.child(DAV, "from").ok_or(BadXml)?;
        let mut scopes = from.children.iter().filter(|c| c.is(DAV, "scope"));
        let scope = scopes.next().ok_or(BadXml)?;
        // (More than one would be answered in part.)
        if scopes.next().is_some() {
            return Err(BadXml);
        }
        let deep = match scope.child(DAV, "depth").map(|d| d.text.trim()) {
            None | Some("infinity") => true,
            Some("1") => false,
            Some(_) => return Err(BadXml),
        };
        let filter = match s.child(DAV, "where") {
            Some(w) if count(w) > MAX_CONDITIONS => return Err(BadXml),
            Some(w) if !w.children.is_empty() => Some(only(w).and_then(filter)?),
            _ => None,
        };
        let mut order = Vec::new();
        for o in s.child(DAV, "orderby").iter().flat_map(|o| &o.children) {
            order.push((field(o)?, o.child(DAV, "descending").is_some()));
        }
        if order.len() > MAX_CONDITIONS {
            return Err(BadXml);
        }
        // (`firstresult` comes in more than one namespace.)
        let number = |name| {
            let l = s.child(DAV, "limit")?;
            let n = l.children.iter().find(|c| c.name == name)?;
            Some(n.text.trim().parse::<u32>().map(i64::from))
        };
        Ok(Search {
            select,
            scope: scope.child(DAV, "href").ok_or(BadXml)?.text.trim().into(),
            deep,
            filter,
            order,
            limit: number("nresults").transpose().map_err(|_| BadXml)?,
            offset: number("firstresult")
                .transpose()
                .map_err(|_| BadXml)?
                .unwrap_or(0),
        })
    }
}

/// How many conditions are in `e`.
fn count(e: &Element) -> usize {
    let own = usize::from(e.child(DAV, "literal").is_some());
    own + e.children.iter().map(count).sum::<usize>()
}

fn only(e: &Element) -> Result<&Element, BadXml> {
    match &e.children[..] {
        [one] => Ok(one),
        _ => Err(BadXml),
    }
}

fn filter(e: &Element) -> Result<Filter, BadXml> {
    if e.ns != DAV {
        return Err(BadXml);
    }
    let op = match e.name.as_str() {
        "and" => return Ok(Filter::And(filters(e)?)),
        "or" => return Ok(Filter::Or(filters(e)?)),
        "not" => return Ok(Filter::Not(Box::new(only(e).and_then(filter)?))),
        "is-collection" => return Ok(Filter::Folder),
        "eq" => Op::Eq,
        "lt" => Op::Lt,
        "lte" => Op::Lte,
        "gt" => Op::Gt,
        "gte" => Op::Gte,
        "like" => Op::Like,
        _ => return Err(BadXml),
    };
    let value = &e.child(DAV, "literal").ok_or(BadXml)?.text;
    // (No name or number has one, and a database refuses it.)
    if value.contains('\0') {
        return Err(BadXml);
    }
    Ok(Filter::Is(op, field(e)?, value.clone()))
}

fn filters(e: &Element) -> Result<Vec<Filter>, BadXml> {
    if e.children.is_empty() {
        return Err(BadXml);
    }
    e.children.iter().map(filter).collect()
}

/// The property in an element's `prop`.
fn field(e: &Element) -> Result<Field, BadXml> {
    let p = only(e.child(DAV, "prop").ok_or(BadXml)?)?;
    Ok(match (p.ns.as_str(), p.name.as_str()) {
        (DAV, "displayname") => Field::Name,
        (DAV, "getcontenttype") => Field::Type,
        // (When a photo was taken: the apps give a file that date.)
        (DAV, "getlastmodified") | (NC, "metadata-photos-original_date_time") => Field::Modified,
        (DAV, "getcontentlength") | (OC, "size") => Field::Size,
        (OC, "fileid" | "id") => Field::Id,
        (OC, "favorite") => Field::Favorite,
        (OC, "owner-id") => Field::Owner,
        _ => Field::Unknown,
    })
}

/// `REPORT` with `oc:filter-files`: what to say of each favorite. Other
/// rules (tags) are not known.
pub fn parse_favorites(body: &str) -> Result<PropFind, BadXml> {
    let root = xml::parse(body)?;
    let rules = root.child(OC, "filter-rules").ok_or(BadXml)?;
    let rule = only(rules)?;
    if !root.is(OC, "filter-files") || !rule.is(OC, "favorite") || rule.text.trim() != "1" {
        return Err(BadXml);
    }
    match root.child(DAV, "prop") {
        Some(p) => PropFind::props(p),
        None => Ok(PropFind::All),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn search(from: &str, rest: &str) -> Result<Search, BadXml> {
        Search::parse(&format!(
            "<d:searchrequest xmlns:d=\"DAV:\" xmlns:oc=\"{OC}\" xmlns:nc=\"{NC}\"><d:basicsearch>\
             <d:select><d:prop><d:getetag/></d:prop></d:select><d:from>{from}</d:from>{rest}\
             </d:basicsearch></d:searchrequest>"
        ))
    }
    const ALL: &str = "<d:scope><d:href>/files/a%20b</d:href><d:depth>infinity</d:depth></d:scope>";

    #[test]
    fn searches() {
        let s = search(
            ALL,
            "<d:where><d:and>\
               <d:or><d:like><d:prop><d:getcontenttype/></d:prop><d:literal>image/%</d:literal></d:like></d:or>\
               <d:not><d:is-collection/></d:not>\
               <d:gte><d:prop><x/></d:prop><d:literal> 1 </d:literal></d:gte></d:and></d:where>\
             <d:orderby><d:order><d:prop><d:getlastmodified/></d:prop><d:descending/></d:order>\
               <d:order><d:prop><oc:size/></d:prop></d:order></d:orderby>\
             <d:limit><d:nresults>5</d:nresults><nc:firstresult>10</nc:firstresult></d:limit>",
        )
        .unwrap();
        assert_eq!(s.scope, "/files/a%20b");
        assert!(s.deep);
        assert_eq!((s.limit, s.offset), (Some(5), 10));
        assert_eq!(s.order, [(Field::Modified, true), (Field::Size, false)]);
        let like = Filter::Is(Op::Like, Field::Type, "image/%".into());
        assert_eq!(
            s.filter,
            Some(Filter::And(vec![
                Filter::Or(vec![like]),
                Filter::Not(Box::new(Filter::Folder)),
                Filter::Is(Op::Gte, Field::Unknown, " 1 ".into()),
            ]))
        );
        let s = search(
            "<d:scope><d:href>/</d:href><d:depth>1</d:depth></d:scope>",
            "",
        )
        .unwrap();
        assert!(!s.deep && s.filter.is_none() && s.order.is_empty() && s.limit.is_none());
    }

    #[test]
    fn fields_and_ops() {
        for (p, f) in [
            ("d:displayname", Field::Name),
            ("nc:metadata-photos-original_date_time", Field::Modified),
            ("d:getcontentlength", Field::Size),
            ("oc:fileid", Field::Id),
            ("oc:favorite", Field::Favorite),
            ("oc:owner-id", Field::Owner),
        ] {
            for (o, op) in [
                ("eq", Op::Eq),
                ("lt", Op::Lt),
                ("lte", Op::Lte),
                ("gt", Op::Gt),
            ] {
                let w = format!(
                    "<d:where><d:{o}><d:prop><{p}/></d:prop><d:literal>x</d:literal></d:{o}></d:where>"
                );
                let got = search(ALL, &w).unwrap().filter;
                assert_eq!(got, Some(Filter::Is(op, f, "x".into())));
            }
        }
    }

    #[test]
    fn refuses() {
        for w in [
            "<d:nope/>",
            "<oc:and/>",
            "<d:and/>",
            "<d:not/>",
            "<d:not><d:is-collection/><d:is-collection/></d:not>",
            "<d:is-collection/><d:is-collection/>",
            "<d:eq><d:literal>1</d:literal></d:eq>",
            "<d:eq><d:prop><oc:size/></d:prop></d:eq>",
            "<d:eq><d:prop/><d:literal>1</d:literal></d:eq>",
            "<d:eq><d:prop><oc:size/></d:prop><d:literal>\0</d:literal></d:eq>",
        ] {
            assert_eq!(
                search(ALL, &format!("<d:where>{w}</d:where>")),
                Err(BadXml),
                "{w}"
            );
        }
        let one = "<d:eq><d:prop><oc:size/></d:prop><d:literal>1</d:literal></d:eq>";
        let many = |n: usize| format!("<d:where><d:or>{}</d:or></d:where>", one.repeat(n));
        assert!(search(ALL, &many(50)).is_ok());
        assert_eq!(search(ALL, &many(51)), Err(BadXml));
        let order = "<d:order><d:prop><oc:size/></d:prop></d:order>".repeat(51);
        assert_eq!(
            search(ALL, &format!("<d:orderby>{order}</d:orderby>")),
            Err(BadXml)
        );
        for l in ["-1", "x", "99999999999"] {
            for n in ["nresults", "firstresult"] {
                let l = format!("<d:limit><d:{n}>{l}</d:{n}></d:limit>");
                assert_eq!(search(ALL, &l), Err(BadXml));
            }
        }
        assert_eq!(search("", ""), Err(BadXml));
        assert_eq!(search(&ALL.repeat(2), ""), Err(BadXml));
        assert_eq!(search(&ALL.replace("infinity", "0"), ""), Err(BadXml));
        assert_eq!(
            search(ALL, "<d:orderby><d:order/></d:orderby>"),
            Err(BadXml)
        );
        assert_eq!(Search::parse("<x/>"), Err(BadXml));
    }

    #[test]
    fn favorites() {
        let r = |rules: &str, rest: &str| {
            parse_favorites(&format!(
                "<oc:filter-files xmlns:d=\"DAV:\" xmlns:oc=\"{OC}\"><oc:filter-rules>{rules}</oc:filter-rules>{rest}</oc:filter-files>"
            ))
        };
        let on = "<oc:favorite>1</oc:favorite>";
        assert_eq!(r(on, ""), Ok(PropFind::All));
        let one = PropFind::Props(vec![(OC.into(), "fileid".into())]);
        assert_eq!(r(on, "<d:prop><oc:fileid/></d:prop>"), Ok(one));
        assert_eq!(r("<oc:favorite>0</oc:favorite>", ""), Err(BadXml));
        assert_eq!(r("<oc:systemtag>1</oc:systemtag>", ""), Err(BadXml));
        assert_eq!(r("", ""), Err(BadXml));
        assert_eq!(parse_favorites("<x/>"), Err(BadXml));
    }
}
