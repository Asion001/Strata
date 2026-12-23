//! Browsing and downloading as the official Nextcloud phone apps do
//! (WebDAV and previews).

mod common;

use axum::body::Body;
use axum::http::{HeaderMap, StatusCode};
use base64::Engine;
use common::{TestApp, app};
use serde_json::{Value, json};
use strata_nc_compat::dav::{DAV, NC, OC};
use strata_nc_compat::xml::{Element, parse};

/// An app signed in as the test's user.
struct Phone<'a> {
    t: &'a TestApp,
    auth: String,
}

impl<'a> Phone<'a> {
    async fn new(t: &'a TestApp) -> Self {
        let me = t.ok("GET", "/api/auth/me", Value::Null).await;
        sqlx::query("INSERT INTO app_passwords (user_id, name, token_hash) VALUES ($1, 'x', $2)")
            .bind(me["id"].as_i64())
            .bind(strata_server::auth::token_hash(&format!("pw{}", me["id"])))
            .execute(&t.st.db)
            .await
            .unwrap();
        let pair = format!("{}:pw{}", me["username"].as_str().unwrap(), me["id"]);
        let pair = base64::engine::general_purpose::STANDARD.encode(pair);
        Self {
            t,
            auth: format!("Basic {pair}"),
        }
    }

    async fn req(
        &self,
        method: &str,
        uri: &str,
        headers: &[(&str, &str)],
        body: &str,
    ) -> (StatusCode, Vec<u8>, HeaderMap) {
        let mut h = vec![("authorization", self.auth.as_str())];
        h.extend(headers);
        self.t
            .raw(method, uri, Body::from(body.to_string()), &h)
            .await
    }

    /// The responses of a PROPFIND for everything.
    async fn propfind(&self, path: &str, depth: &str) -> Vec<Item> {
        let uri = format!("/remote.php/dav/files/admin{path}");
        let (s, b, h) = self.req("PROPFIND", &uri, &[("depth", depth)], "").await;
        assert_eq!(
            s,
            StatusCode::MULTI_STATUS,
            "{}",
            String::from_utf8_lossy(&b)
        );
        assert!(h["content-type"].to_str().unwrap().contains("xml"));
        items(&b)
    }

    async fn etag(&self, path: &str) -> String {
        self.propfind(path, "0").await[0].get(DAV, "getetag")
    }
}

struct Item {
    href: String,
    prop: Element,
}

impl Item {
    fn get(&self, ns: &str, name: &str) -> String {
        let p = self.prop.child(ns, name);
        p.unwrap_or_else(|| panic!("{name}: {:?}", self.prop))
            .text
            .clone()
    }
    fn is_dir(&self) -> bool {
        let t = self.prop.child(DAV, "resourcetype").unwrap();
        t.child(DAV, "collection").is_some()
    }
}

fn items(body: &[u8]) -> Vec<Item> {
    let root = parse(std::str::from_utf8(body).unwrap()).unwrap();
    assert!(root.is(DAV, "multistatus"));
    root.children
        .iter()
        .map(|r| Item {
            href: r.child(DAV, "href").unwrap().text.clone(),
            prop: r
                .child(DAV, "propstat")
                .unwrap()
                .child(DAV, "prop")
                .unwrap()
                .clone(),
        })
        .collect()
}

fn find<'a>(l: &'a [Item], name: &str) -> &'a Item {
    l.iter()
        .find(|i| i.get(DAV, "displayname") == name)
        .unwrap_or_else(|| panic!("no {name}"))
}

/// A second connection (a local folder), mounted.
async fn mount(t: &TestApp, dir: &str, path: &str, mode: &str) -> i64 {
    let root = t.dir.path().join("local").join(dir);
    std::fs::create_dir_all(&root).unwrap();
    let c = t
        .ok(
            "POST",
            "/api/connections",
            json!({ "name": dir, "config": { "kind": "local", "path": dir } }),
        )
        .await;
    let m = t
        .ok(
            "POST",
            "/api/mounts",
            json!({ "path": path, "connection_id": c["id"], "base_path": "", "mode": mode }),
        )
        .await;
    m["id"].as_i64().unwrap()
}

#[tokio::test]
async fn browses_a_folder() {
    let Some(t) = app().await else { return };
    t.upload("docs/50% & more?/ünï 😀.txt", b"hello").await;
    t.upload("docs/photo.jpg", b"not really").await;
    t.upload("docs/a#b.pdf", b"x").await;
    let p = Phone::new(&t).await;

    let l = p.propfind("/docs", "1").await;
    assert_eq!(l.len(), 4);
    assert_eq!(l[0].href, "/remote.php/dav/files/admin/docs/");
    assert!(l[0].is_dir());
    assert_eq!(l[0].get(DAV, "displayname"), "docs");
    let sub = find(&l, "50% & more?");
    assert_eq!(
        sub.href,
        "/remote.php/dav/files/admin/docs/50%25%20%26%20more%3F/"
    );
    assert!(sub.is_dir());
    let jpg = find(&l, "photo.jpg");
    assert_eq!(jpg.href, "/remote.php/dav/files/admin/docs/photo.jpg");
    assert_eq!(jpg.get(DAV, "getcontentlength"), "10");
    assert_eq!(jpg.get(DAV, "getcontenttype"), "image/jpeg");
    assert_eq!(jpg.get(NC, "has-preview"), "true");
    assert_eq!(jpg.get(OC, "owner-id"), "admin");
    assert_eq!(jpg.get(OC, "permissions"), "G");
    assert!(jpg.get(DAV, "getlastmodified").ends_with(" GMT"));
    assert_eq!(find(&l, "a#b.pdf").get(NC, "has-preview"), "false");
    // The id carries the number and this installation's name.
    let (id, n) = (jpg.get(OC, "id"), jpg.get(OC, "fileid"));
    assert_eq!(id, format!("{:0>8}{}", n, t.st.instance));

    // Its href leads to it, by either base address.
    let l = p.propfind("/docs/50%25%20%26%20more%3F/", "1").await;
    let file = find(&l, "ünï 😀.txt");
    let (s, b, h) = p.req("GET", &file.href, &[], "").await;
    assert_eq!((s, b.as_slice()), (StatusCode::OK, b"hello".as_slice()));
    assert_eq!(h["etag"].to_str().unwrap(), file.get(DAV, "getetag"));
    assert_eq!(h["oc-etag"], h["etag"]);
    assert_eq!(
        h["last-modified"].to_str().unwrap(),
        file.get(DAV, "getlastmodified")
    );
    assert!(
        h["content-disposition"]
            .to_str()
            .unwrap()
            .starts_with("attachment")
    );
    let old = file.href.replace("dav/files/admin", "webdav");
    let (s, b, _) = p.req("GET", &old, &[("range", "bytes=1-2")], "").await;
    assert_eq!(
        (s, b.as_slice()),
        (StatusCode::PARTIAL_CONTENT, b"el".as_slice())
    );
    let etag = file.get(DAV, "getetag");
    let (s, _, _) = p.req("GET", &old, &[("if-none-match", &etag)], "").await;
    assert_eq!(s, StatusCode::NOT_MODIFIED);
    let (s, b, h) = p.req("HEAD", &old, &[], "").await;
    assert_eq!((s, b.len()), (StatusCode::OK, 0));
    assert_eq!(h["content-length"], "5");

    // One file.
    let one = p.propfind("/docs/photo.jpg", "0").await;
    assert_eq!(one.len(), 1);
    assert_eq!(one[0].get(OC, "id"), id);
    assert_eq!(p.propfind("/docs/photo.jpg", "1").await.len(), 1);
}

#[tokio::test]
async fn answers_only_what_is_asked() {
    let Some(t) = app().await else { return };
    let p = Phone::new(&t).await;
    let uri = "/remote.php/dav/files/admin/";
    let ask = "<?xml version=\"1.0\"?><d:propfind xmlns:d=\"DAV:\" xmlns:nc=\"http://nextcloud.org/ns\">\
        <d:prop><d:displayname/><nc:note/></d:prop></d:propfind>";
    let (s, b, _) = p.req("PROPFIND", uri, &[("depth", "0")], ask).await;
    assert_eq!(s, StatusCode::MULTI_STATUS);
    let text = String::from_utf8(b).unwrap();
    assert!(text.contains(
        "<d:prop><d:displayname>admin</d:displayname></d:prop><d:status>HTTP/1.1 200 OK"
    ));
    assert!(text.contains("<d:prop><nc:note/></d:prop><d:status>HTTP/1.1 404 Not Found"));

    let big = "x".repeat(70_000);
    for (depth, body, status) in [
        ("infinity", "", StatusCode::FORBIDDEN),
        ("0", "<nope/>", StatusCode::BAD_REQUEST),
        ("0", big.as_str(), StatusCode::BAD_REQUEST),
    ] {
        let (s, b, _) = p.req("PROPFIND", uri, &[("depth", depth)], body).await;
        assert_eq!(s, status);
        assert!(
            parse(std::str::from_utf8(&b).unwrap())
                .unwrap()
                .is(DAV, "error")
        );
    }
}

#[tokio::test]
async fn other_requests() {
    let Some(t) = app().await else { return };
    t.upload("d/a.txt", b"a").await;
    let p = Phone::new(&t).await;
    let root = "/remote.php/dav/files/admin";
    let (s, _, h) = p.req("OPTIONS", root, &[], "").await;
    assert_eq!((s, h["dav"].to_str().unwrap()), (StatusCode::OK, "1"));
    assert!(h["allow"].to_str().unwrap().contains("PROPFIND"));
    for (method, path, status) in [
        ("HEAD", "/d", 200),
        ("HEAD", "/nope", 404),
        ("GET", "/d", 405),
        ("PATCH", "/d", 405),
        ("PROPFIND", "/nope", 404),
        ("PROPFIND", "/d/a.txt/b", 404),
        ("PROPFIND", "/d/%2e%2e", 400),
    ] {
        let (s, _, _) = p.req(method, &format!("{root}{path}"), &[], "").await;
        assert_eq!(s.as_u16(), status, "{method} {path}");
    }
    // Nobody else's files, whether they exist or not.
    for path in ["dav/files/bob/", "dav/files/", "dav/", "nope"] {
        let (s, _, _) = p
            .req("PROPFIND", &format!("/remote.php/{path}"), &[], "")
            .await;
        assert_eq!(s, StatusCode::NOT_FOUND, "{path}");
    }
    // The web app's session does not work here.
    let (s, _, h) = t.raw("PROPFIND", root, Body::empty(), &[]).await;
    assert_eq!(s, StatusCode::UNAUTHORIZED);
    assert!(h.contains_key("www-authenticate"));
}

#[tokio::test]
async fn mounts_nest() {
    let Some(t) = app().await else { return };
    t.upload("a/x.txt", b"x").await;
    let outer = mount(&t, "outer", "disk", "raw").await;
    let inner = mount(&t, "inner", "disk/deep", "hashed").await;
    let files = t.dir.path().join("local");
    std::fs::create_dir_all(files.join("outer/sub")).unwrap();
    std::fs::write(files.join("outer/sub/r.txt"), "raw").unwrap();
    t.upload("disk/deep/h.txt", b"hashed").await;
    let p = Phone::new(&t).await;

    let l = p.propfind("", "1").await;
    let disk = find(&l, "disk");
    assert!(disk.is_dir());
    assert_eq!(disk.get(NC, "mount-type"), "external");
    assert_eq!(disk.get(OC, "permissions"), "GM");
    let l = p.propfind("/disk", "1").await;
    // The same answers about a mount from its parent and from itself.
    for name in ["id", "fileid", "permissions"] {
        assert_eq!(l[0].get(OC, name), disk.get(OC, name));
    }
    assert_eq!(
        l[0].get(DAV, "getlastmodified"),
        disk.get(DAV, "getlastmodified")
    );
    assert_ne!(find(&l, "deep").get(OC, "id"), disk.get(OC, "id"));
    assert_ne!(inner, outer);

    // A raw file: the same id and ETag listed, asked for and downloaded.
    let l = p.propfind("/disk/sub", "1").await;
    let r = find(&l, "r.txt");
    let one = p.propfind("/disk/sub/r.txt", "0").await;
    assert_eq!(one[0].get(OC, "id"), r.get(OC, "id"));
    assert_eq!(one[0].get(DAV, "getetag"), r.get(DAV, "getetag"));
    let (_, b, h) = p.req("GET", &r.href, &[], "").await;
    assert_eq!(b, b"raw");
    assert_eq!(h["etag"].to_str().unwrap(), r.get(DAV, "getetag"));

    // One asked for before its folder was ever listed gets its id too.
    std::fs::write(files.join("outer/new.txt"), "n").unwrap();
    let before = p.etag("/disk/sub").await;
    let id = p.propfind("/disk/new.txt", "0").await[0].get(OC, "id");
    // (And everyone hears of the file: it is a change like any other.)
    assert_ne!(p.etag("/disk/sub").await, before);
    let l = p.propfind("/disk", "1").await;
    assert_eq!(find(&l, "new.txt").get(OC, "id"), id);
}

#[tokio::test]
async fn folder_etags_change_with_anything_below() {
    // (As it is set by default: the web app's listings don't wait.)
    let Some(t) = common::app_with(|c| c.raw_background_rescan = true).await else {
        return;
    };
    t.upload("a/b/c/x.txt", b"x").await;
    t.upload("other/y.txt", b"y").await;
    mount(&t, "disk", "a/b/disk", "raw").await;
    mount(&t, "side", "side", "hashed").await;
    let p = Phone::new(&t).await;
    p.propfind("/a/b/disk", "1").await;
    let (root, a, side) = (p.etag("").await, p.etag("/a").await, p.etag("/side").await);
    assert_eq!(p.etag("/a").await, a, "stays while nothing changes");
    // (The same from the parent's listing.)
    let l = p.propfind("", "1").await;
    assert_eq!(find(&l, "a").get(DAV, "getetag"), a);
    assert_eq!(find(&l, "side").get(DAV, "getetag"), side);

    // Deep down.
    t.upload("a/b/c/z.txt", b"z").await;
    let (root2, a2) = (p.etag("").await, p.etag("/a").await);
    assert!(root2 != root && a2 != a);
    assert_eq!(p.etag("/side").await, side, "another mount's is its own");
    // In a mount below.
    t.upload("a/b/disk/w.txt", b"w").await;
    let (root3, a3) = (p.etag("").await, p.etag("/a").await);
    assert!(root3 != root2 && a3 != a2);
    // A file put into a raw folder behind Strata's back.
    let disk = p.etag("/a/b/disk").await;
    std::fs::write(t.dir.path().join("local/disk/v.txt"), "v").unwrap();
    assert_ne!(p.etag("/a/b/disk").await, disk);
    // A mount added.
    let a4 = p.etag("/a").await;
    mount(&t, "more", "a/more", "hashed").await;
    assert_ne!(p.etag("/a").await, a4);
}

#[tokio::test]
async fn a_long_listing_is_whole() {
    let Some(t) = app().await else { return };
    t.upload("many/a.txt", b"a").await;
    sqlx::query(
        "INSERT INTO nodes (volume_id, parent, name, is_dir, etag)
         SELECT volume_id, parent, 'f' || i, FALSE, 'e' || i
         FROM nodes, generate_series(1, 1000) i WHERE name = 'a.txt'",
    )
    .execute(&t.st.db)
    .await
    .unwrap();
    let p = Phone::new(&t).await;
    let (_, b, _) = p.req("PROPFIND", "/remote.php/webdav/many", &[], "").await;
    let text = String::from_utf8(b).unwrap();
    assert!(text.ends_with("</d:response></d:multistatus>\n"));
    let hrefs: std::collections::HashSet<_> = text.split("<d:href>").skip(1).collect();
    assert_eq!(hrefs.len(), 1002);
}

#[tokio::test]
async fn ids_stay_with_a_file() {
    let Some(t) = app().await else { return };
    t.upload("a/x.txt", b"x").await;
    let p = Phone::new(&t).await;
    let id = p.propfind("/a/x.txt", "0").await[0].get(OC, "id");
    t.ok(
        "POST",
        "/api/files/move",
        json!({ "from": "a/x.txt", "to": "y.txt" }),
    )
    .await;
    let now = &p.propfind("/y.txt", "0").await[0];
    assert_eq!(now.get(OC, "id"), id);
    t.upload_replacing("y.txt", b"changed").await;
    let after = &p.propfind("/y.txt", "0").await[0];
    assert_eq!(after.get(OC, "id"), id);
    assert_ne!(after.get(DAV, "getetag"), now.get(DAV, "getetag"));
}

#[tokio::test]
async fn previews() {
    let Some(mut t) = app().await else { return };
    let mut png = std::io::Cursor::new(Vec::new());
    image::RgbImage::new(300, 200)
        .write_to(&mut png, image::ImageFormat::Png)
        .unwrap();
    t.upload("pics/ü.png", png.get_ref()).await;
    t.upload("pics/broken.png", b"no image").await;
    t.upload("pics/a.txt", b"text").await;
    let admin = t.cookie.clone();
    {
        let p = Phone::new(&t).await;
        let l = p.propfind("/pics", "1").await;
        let id = find(&l, "ü.png").get(OC, "fileid");
        for uri in [
            format!("/index.php/core/preview?fileId={id}&x=100&y=50&a=1&mode=cover&forceIcon=0"),
            "/index.php/core/preview.png?file=%2Fpics%2F%C3%BC.png&x=100&y=100".into(),
            "/index.php/apps/files/api/v1/thumbnail/100/100/pics/%C3%BC.png".into(),
        ] {
            let (s, b, h) = p.req("GET", &uri, &[], "").await;
            assert_eq!(s, StatusCode::OK, "{uri}");
            assert_eq!(h["content-type"], "image/jpeg");
            assert_eq!(h["cache-control"], "private, no-cache");
            // (The S tier, never upscaled: the image as it is.)
            let img = image::load_from_memory(&b).unwrap();
            assert_eq!((img.width(), img.height()), (300, 200), "{uri}");
        }
        let txt = find(&l, "a.txt").get(OC, "fileid");
        let broken = find(&l, "broken.png").get(OC, "fileid");
        let folder = l[0].get(OC, "fileid");
        for q in [
            "".to_string(),
            "?fileId=999999".into(),
            format!("?fileId={txt}"),
            format!("?fileId={broken}"),
            format!("?fileId={folder}"),
            "?file=nope.png".into(),
        ] {
            let (s, _, _) = p
                .req("GET", &format!("/index.php/core/preview{q}"), &[], "")
                .await;
            assert_eq!(s, StatusCode::NOT_FOUND, "{q}");
        }
        // Covered by a mount: not in the tree any more.
        mount(&t, "over", "pics", "hashed").await;
        let uri = format!("/index.php/core/preview?fileId={id}");
        assert_eq!(p.req("GET", &uri, &[], "").await.0, StatusCode::NOT_FOUND);
    }
    // Someone else's file.
    let id: i64 = sqlx::query_scalar("SELECT id FROM nodes WHERE name = 'ü.png'")
        .fetch_one(&t.st.db)
        .await
        .unwrap();
    let bob = json!({ "username": "bob", "password": "password456" });
    t.ok("POST", "/api/admin/users", bob).await;
    t.login("bob", "password456").await;
    let p = Phone::new(&t).await;
    let uri = format!("/index.php/core/preview?fileId={id}");
    assert_eq!(p.req("GET", &uri, &[], "").await.0, StatusCode::NOT_FOUND);
    assert_ne!(admin, t.cookie);
}
