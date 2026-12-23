//! The phone apps' XML requests: any body is parsed or refused, and what is
//! asked for by name can always be written into a valid answer.
#![no_main]

use libfuzzer_sys::fuzz_target;
use strata_nc_compat::dav::{self, DAV, OC, PropFind, Value};
use strata_nc_compat::xml;

fuzz_target!(|data: &[u8]| {
    let Ok(text) = std::str::from_utf8(data) else {
        return;
    };
    let _ = strata_nc_compat::search::Search::parse(text);
    let _ = strata_nc_compat::search::parse_favorites(text);
    if let Ok(changes) = dav::parse_patch(text) {
        let went: Vec<_> = changes.into_iter().map(|(n, _)| (n, "200 OK")).collect();
        let answer = dav::patched("/x", &went);
        let root = xml::parse(&answer).expect("the answer is valid");
        assert_eq!(root.children[0].children.len(), went.len() + 1);
    }
    let Ok(ask) = PropFind::parse(text) else {
        return;
    };
    let has = [
        (DAV, "resourcetype", Value::Collection),
        (DAV, "displayname", text.into()),
        (OC, "size", 1.into()),
    ];
    let mut answer = dav::start();
    dav::response(&mut answer, "/x/", &ask, &has);
    answer.push_str(dav::END);
    let root = xml::parse(&answer).expect("the answer is valid");
    assert!(root.is(DAV, "multistatus"));
    if let PropFind::Props(names) = ask {
        let answered: usize = root.children[0]
            .children
            .iter()
            .filter_map(|p| p.child(DAV, "prop"))
            .map(|p| p.children.len())
            .sum();
        assert_eq!(answered, names.len());
    }
});
