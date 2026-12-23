//! What the official Nextcloud phone apps search for: photos by date, names,
//! favorites.

mod common;
mod phone;

use axum::http::StatusCode;
use common::app;
use phone::{Item, Phone, items, mount};
use serde_json::json;
use strata_nc_compat::dav::{DAV, NC, OC};

const F: &str = "/remote.php/dav/files/admin/";

fn query(scope: &str, rest: &str) -> String {
    format!(
        "<?xml version=\"1.0\"?><d:searchrequest xmlns:d=\"DAV:\" xmlns:oc=\"{OC}\" xmlns:nc=\"{NC}\">\
         <d:basicsearch><d:select><d:prop><d:displayname/><d:getetag/><oc:id/><oc:fileid/><oc:favorite/>\
         <d:resourcetype/><d:getlastmodified/><nc:metadata-photos-original_date_time/></d:prop></d:select>\
         <d:from><d:scope><d:href>{scope}</d:href><d:depth>infinity</d:depth></d:scope></d:from>{rest}\
         </d:basicsearch></d:searchrequest>"
    )
}

fn is(op: &str, prop: &str, value: &str) -> String {
    format!("<d:{op}><d:prop><{prop}/></d:prop><d:literal>{value}</d:literal></d:{op}>")
}

fn by(prop: &str, way: &str) -> String {
    format!("<d:orderby><d:order><d:prop><{prop}/></d:prop><d:{way}/></d:order></d:orderby>")
}

impl Phone<'_> {
    async fn search(&self, scope: &str, rest: &str) -> Vec<Item> {
        let q = query(scope, rest);
        let (s, b, _) = self.req("SEARCH", "/remote.php/dav/", &[], q).await;
        let text = String::from_utf8_lossy(&b).into_owned();
        assert_eq!(s, StatusCode::MULTI_STATUS, "{text}");
        items(&b)
    }

    /// The paths found by a condition, in order.
    async fn paths(&self, cond: &str) -> Vec<String> {
        let rest = format!("<d:where>{cond}</d:where>");
        hrefs(&self.search("/files/admin", &rest).await)
    }

    async fn patch(&self, path: &str, props: &str) -> (StatusCode, String) {
        let body = format!(
            "<d:propertyupdate xmlns:d=\"DAV:\" xmlns:oc=\"{OC}\"><d:set><d:prop>{props}</d:prop></d:set></d:propertyupdate>"
        );
        let uri = format!("{F}{path}");
        let (s, b, _) = self.req("PROPPATCH", &uri, &[], body).await;
        (s, String::from_utf8(b).unwrap())
    }

    async fn star(&self, path: &str, on: &str) {
        let p = format!("<oc:favorite>{on}</oc:favorite>");
        let (s, b) = self.patch(path, &p).await;
        assert_eq!(s, StatusCode::MULTI_STATUS);
        assert!(b.contains("200 OK"), "{path}: {b}");
    }

    async fn starred(&self, below: &str) -> Vec<String> {
        let body = format!(
            "<oc:filter-files xmlns:d=\"DAV:\" xmlns:oc=\"{OC}\"><oc:filter-rules><oc:favorite>1</oc:favorite></oc:filter-rules></oc:filter-files>"
        );
        let uri = format!("{F}{below}");
        let (s, b, _) = self.req("REPORT", &uri, &[], body).await;
        assert_eq!(s, StatusCode::MULTI_STATUS);
        let l = items(&b);
        assert!(l.iter().all(|i| i.get(OC, "favorite") == "1"));
        hrefs(&l)
    }

    async fn put(&self, path: &str, date: &str) {
        let h = [("x-oc-mtime", date)];
        let uri = format!("{F}{path}");
        let (s, _, _) = self.req("PUT", &uri, &h, path.to_string()).await;
        assert_eq!(s, StatusCode::CREATED, "{path}");
    }
}

fn hrefs(l: &[Item]) -> Vec<String> {
    let path = |i: &Item| i.href.strip_prefix(F).unwrap().to_string();
    l.iter().map(path).collect()
}

#[tokio::test]
async fn photos_by_date() {
    let Some(t) = app().await else { return };
    mount(&t, "raw", "r", "raw").await;
    t.ok("POST", "/api/files/mkdir", json!({ "path": "h.jpg" }))
        .await;
    let p = Phone::new(&t).await;
    p.put("h.jpg/1.JPG", "1500000001").await;
    p.put("r/2.cr3", "1500000002").await;
    p.put("h.jpg/3%20%C3%BC.mov", "1500000003").await;
    p.put("r/4.jpg", "1500000004").await;
    p.put("r/notes.txt", "1500000003").await;
    p.put("h.jpg/jpg", "1500000003").await;

    // As the media tab asks, a page at a time.
    let media = format!(
        "<d:or>{}{}</d:or>",
        is("like", "d:getcontenttype", "image/%"),
        is("like", "d:getcontenttype", "video/%")
    );
    let page = |before: &str, n: u32| {
        format!(
            "<d:where><d:and>{media}{}</d:and></d:where>{}<d:limit><d:nresults>{n}</d:nresults></d:limit>",
            is("lt", "d:getlastmodified", before),
            by("d:getlastmodified", "descending"),
        )
    };
    let l = p
        .search("/files/admin/", &page("2030-01-01T00:00:00Z", 3))
        .await;
    assert_eq!(hrefs(&l), ["r/4.jpg", "h.jpg/3%20%C3%BC.mov", "r/2.cr3"]);
    assert_eq!(
        l[2].get(NC, "metadata-photos-original_date_time"),
        "1500000002"
    );
    let l = p.search("/files/admin", &page("1500000002", 3)).await;
    assert_eq!(hrefs(&l), ["h.jpg/1.JPG"]);
    // The same as in a listing.
    let listed = &p.propfind("/h.jpg/1.JPG", "0").await[0];
    for (ns, n) in [(DAV, "getetag"), (OC, "id"), (DAV, "getlastmodified")] {
        assert_eq!(l[0].get(ns, n), listed.get(ns, n), "{n}");
    }

    // In one folder.
    for scope in ["/files/admin/r", "/remote.php/dav/files/admin/r/"] {
        let l = p
            .search(scope, &format!("<d:where>{media}</d:where>"))
            .await;
        assert_eq!(hrefs(&l), ["r/2.cr3", "r/4.jpg"]);
    }
    let q = query("/files/admin", "<d:where><d:is-collection/></d:where>");
    let q = q.replace("infinity", "1");
    let (_, b, _) = p.req("SEARCH", "/remote.php/dav", &[], q).await;
    assert_eq!(hrefs(&items(&b)), ["h.jpg/", "r/"]);
    let q = query("/files/admin/h.jpg", "").replace("infinity", "1");
    let (_, b, _) = p.req("SEARCH", "/remote.php/dav", &[], q).await;
    assert_eq!(items(&b).len(), 3);
}

#[tokio::test]
async fn conditions() {
    let Some(t) = app().await else { return };
    mount(&t, "raw", "a/r", "raw").await;
    let p = Phone::new(&t).await;
    for (i, f) in ["b.txt", "a/50%_x.pdf", "a/r/c", "back\\slash.txt"]
        .iter()
        .enumerate()
    {
        let f = f.replace('%', "%25").replace('\\', "%5C");
        p.put(&f, &(1_500_000_000 + i).to_string()).await;
    }
    let one = |s: &str| vec![s.to_string()];
    let name = |v: &str| is("like", "d:displayname", v);
    assert_eq!(p.paths(&name("B.TXT")).await, one("b.txt"));
    assert_eq!(p.paths(&is("eq", "d:displayname", "B.TXT")).await, [""; 0]);
    assert_eq!(p.paths(&name("back\\%")).await, one("back%5Cslash.txt"));
    assert_eq!(p.paths(&name("%\\")).await, [""; 0]);
    assert_eq!(p.paths(&name("'; --")).await, [""; 0]);
    assert_eq!(p.paths(&name("%.txt")).await.len(), 2);
    let kind = |op: &str, v: &str| is(op, "d:getcontenttype", v);
    assert_eq!(
        p.paths(&kind("eq", "application/pdf")).await,
        one("a/50%25_x.pdf")
    );
    assert_eq!(
        p.paths(&kind("eq", "application/octet-stream")).await,
        one("a/r/c")
    );
    let folders = "<d:is-collection/>".to_string();
    assert_eq!(p.paths(&folders).await, ["a/", "a/r/"]);
    let files = "<d:not><d:is-collection/></d:not>";
    assert_eq!(p.paths(files).await.len(), 4);

    // A scope written as it is.
    t.ok("POST", "/api/files/mkdir", json!({ "path": "My #1?" }))
        .await;
    p.put("My%20%231%3F/in", "1500000000").await;
    for scope in ["/files/admin/My #1?", "https://x/files/admin/My%20%231%3F"] {
        assert_eq!(p.search(scope, "").await.len(), 1, "{scope}");
    }
    t.ok("POST", "/api/files/delete", json!({ "paths": ["My #1?"] }))
        .await;

    // By id, as listed: a file, and a mount.
    for path in ["b.txt", "a/r/c", "a/r"] {
        let i = &p.propfind(&format!("/{path}"), "0").await[0];
        for n in ["id", "fileid"] {
            let l = p.paths(&is("eq", "oc:fileid", &i.get(OC, n))).await;
            assert_eq!(l.len(), 1, "{path}");
            assert_eq!(l[0].trim_end_matches('/'), path);
        }
    }
    let all = p.search("/files/admin", "").await;
    assert_eq!(all.len(), 6);
    for (cond, n) in [
        (is("gte", "oc:size", "11"), 2),
        (is("gt", "d:getcontentlength", "13"), 1),
        (is("lte", "d:getlastmodified", "1500000000"), 1),
        (is("eq", "oc:owner-id", "admin"), 6),
        (is("eq", "oc:owner-id", "eve"), 0),
        // What isn't known is neither so nor not.
        (is("eq", "nc:hidden", "1"), 0),
        (format!("<d:not>{}</d:not>", is("eq", "nc:hidden", "1")), 0),
        (is("like", "oc:size", "1%"), 0),
        (is("eq", "oc:favorite", "0"), 6),
    ] {
        assert_eq!(p.paths(&cond).await.len(), n, "{cond}");
    }
    for prop in [
        "oc:size",
        "oc:fileid",
        "d:displayname",
        "d:getcontenttype",
        "nc:x",
    ] {
        assert_eq!(
            p.search("/files/admin", &by(prop, "ascending")).await.len(),
            6
        );
    }

    // What a mount hides isn't found.
    t.ok("POST", "/api/files/mkdir", json!({ "path": "over" }))
        .await;
    p.put("over/hidden.txt", "1500000000").await;
    mount(&t, "raw2", "over", "raw").await;
    assert_eq!(p.paths(&name("hidden%")).await, [""; 0]);

    for bad in [
        is("eq", "oc:size", "x"),
        is("eq", "oc:fileid", ""),
        is("lt", "d:getlastmodified", "soon"),
        "<d:nope/>".into(),
    ] {
        let q = query("/files/admin", &format!("<d:where>{bad}</d:where>"));
        let (s, _, _) = p.req("SEARCH", "/remote.php/dav", &[], q).await;
        assert_eq!(s, StatusCode::BAD_REQUEST, "{bad}");
    }
    for (scope, status) in [
        ("/files/eve", StatusCode::NOT_FOUND),
        ("/files/", StatusCode::NOT_FOUND),
        ("http://x", StatusCode::NOT_FOUND),
        ("/files/admin/%ff", StatusCode::BAD_REQUEST),
    ] {
        let (s, _, _) = p
            .req("SEARCH", "/remote.php/dav", &[], query(scope, ""))
            .await;
        assert_eq!(s, status, "{scope}");
    }
    let (s, _, _) = p.req("OPTIONS", "/remote.php/dav/", &[], "").await;
    assert_eq!(s, StatusCode::OK);
    let (s, _, _) = p.req("PUT", "/remote.php/dav/", &[], "").await;
    assert_eq!(s, StatusCode::NOT_FOUND);
    let (s, _, _) = p.req("SEARCH", "/remote.php/dav/", &[], vec![0xff]).await;
    assert_eq!(s, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn favorites() {
    let Some(mut t) = app().await else { return };
    mount(&t, "raw", "r", "raw").await;
    t.ok("POST", "/api/files/mkdir", json!({ "path": "h/sub" }))
        .await;
    {
        let p = Phone::new(&t).await;
        p.put("h/sub/a%20b", "1500000000").await;
        p.put("r/c", "1500000000").await;
        for path in ["h/sub", "h/sub/a%20b", "r/c", "r"] {
            p.star(path, "1").await;
            p.star(path, "1").await;
        }
        assert_eq!(p.starred("").await, ["h/sub/", "h/sub/a%20b", "r/", "r/c"]);
        assert_eq!(p.starred("h").await, ["h/sub/", "h/sub/a%20b"]);
        assert_eq!(p.propfind("/r", "0").await[0].get(OC, "favorite"), "1");
        let l = p.propfind("", "1").await;
        assert_eq!(phone::find(&l, "r").get(OC, "favorite"), "1");
        assert_eq!(phone::find(&l, "h").get(OC, "favorite"), "0");

        // They go along: renamed, to another storage and within it.
        let mv = |a: &str, b: &str| json!({ "from": a, "to": b });
        t.ok("POST", "/api/files/move", mv("h/sub", "h/new")).await;
        t.ok("POST", "/api/files/move", mv("h/new", "r/new")).await;
        t.ok("POST", "/api/files/move", mv("r/c", "h/c")).await;
        assert_eq!(p.starred("").await, ["h/c", "r/", "r/new/", "r/new/a%20b"]);
        // Over what was starred there, and is gone from the disk.
        p.put("r/d", "1500000000").await;
        p.star("r/d", "1").await;
        std::fs::remove_file(t.dir.path().join("local/raw/d")).unwrap();
        t.ok("POST", "/api/files/move", mv("h/c", "r/d")).await;
        assert_eq!(p.starred("").await, ["r/", "r/d", "r/new/", "r/new/a%20b"]);
        t.ok("POST", "/api/files/move", mv("r/d", "h/c")).await;
        p.put("r/e", "1500000000").await;
        p.star("r/e", "1").await;
        std::fs::remove_file(t.dir.path().join("local/raw/e")).unwrap();
        p.put("h/plain", "1500000000").await;
        t.ok("POST", "/api/files/move", mv("h/plain", "r/e")).await;
        p.star("r", "0").await;
        p.star("r/new", "0").await;
        t.ok("POST", "/api/files/delete", json!({ "paths": ["h/c"] }))
            .await;
        assert_eq!(p.starred("").await, ["r/new/a%20b"]);

        // Removed as WebDAV has it.
        let body = format!(
            "<d:propertyupdate xmlns:d=\"DAV:\" xmlns:oc=\"{OC}\"><d:remove><d:prop><oc:favorite/></d:prop></d:remove></d:propertyupdate>"
        );
        let uri = format!("{F}r/new/a%20b");
        p.req("PROPPATCH", &uri, &[], body).await;
        assert_eq!(p.starred("").await, [""; 0]);
        p.star("r/new", "1").await;

        let fav = "<oc:favorite>1</oc:favorite>";
        assert!(p.patch("", fav).await.1.contains("403 Forbidden"));
        assert_eq!(p.patch("none", fav).await.0, StatusCode::NOT_FOUND);
        for (method, uri) in [("PROPPATCH", F), ("REPORT", F)] {
            let (s, _, _) = p.req(method, uri, &[], "<x/>").await;
            assert_eq!(s, StatusCode::BAD_REQUEST);
        }
    }
    // Each has their own.
    let eve = json!({ "username": "eve", "password": "password123", "is_admin": false });
    t.ok("POST", "/api/admin/users", eve).await;
    t.login("eve", "password123").await;
    let me = t.ok("GET", "/api/auth/me", json!(null)).await;
    let n: Vec<_> = strata_server::favorites::of(&t.st, me["id"].as_i64().unwrap())
        .await
        .unwrap();
    assert_eq!(n, []);
}

#[tokio::test]
async fn dates_are_set() {
    let Some(t) = app().await else { return };
    mount(&t, "raw", "r", "raw").await;
    t.ok("POST", "/api/files/mkdir", json!({ "path": "h" }))
        .await;
    let p = Phone::new(&t).await;
    for path in ["h/a", "r/a"] {
        p.put(path, "1400000000").await;
        let date = "<d:lastmodified>1500000000</d:lastmodified>";
        // All or nothing.
        let both = format!("{date}<oc:tag>x</oc:tag>");
        let (_, b) = p.patch(path, &both).await;
        assert!(b.contains("424 Failed") && b.contains("403 Forbidden") && !b.contains("200 OK"));
        let get =
            async || p.propfind(&format!("/{path}"), "0").await[0].get(DAV, "getlastmodified");
        assert_eq!(get().await, "Tue, 13 May 2014 16:53:20 GMT");
        let (_, b) = p.patch(path, date).await;
        assert!(b.contains("200 OK"), "{b}");
        assert_eq!(get().await, "Fri, 14 Jul 2017 02:40:00 GMT");
        assert_eq!(t.download(path).await, path.as_bytes());
        let (_, b) = p.patch(path, "<d:lastmodified>x</d:lastmodified>").await;
        assert!(b.contains("403 Forbidden"));
    }
    // A date it can't keep: said of that, and nothing starred.
    let both = "<oc:favorite>1</oc:favorite><d:lastmodified>10413792000</d:lastmodified>";
    let (s, b) = p.patch("r/a", both).await;
    assert_eq!(s, StatusCode::MULTI_STATUS);
    let (star, date) = b.split_once("424 Failed").unwrap();
    assert!(star.contains("favorite") && date.contains("403 Forbidden"));
    assert_eq!(p.propfind("/r/a", "0").await[0].get(OC, "favorite"), "0");
    let (_, b) = p.patch("h", "<d:lastmodified>1</d:lastmodified>").await;
    assert!(b.contains("403 Forbidden"));
}
