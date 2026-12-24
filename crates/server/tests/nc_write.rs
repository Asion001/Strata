//! Uploading, moving and deleting as the official Nextcloud phone apps do.

mod common;
mod phone;

use axum::body::Body;
use axum::http::{HeaderMap, StatusCode};
use bytes::Bytes;
use common::{TestApp, app, app_with, pseudo};
use futures::StreamExt;
use phone::{Phone, find, mount};
use serde_json::{Value, json};
use strata_nc_compat::dav::{DAV, OC};
use strata_server::error::ApiError;
use strata_server::vfs;

const F: &str = "/remote.php/dav/files/admin/";

impl Phone<'_> {
    async fn put(&self, path: &str, data: &[u8], h: &[(&str, &str)]) -> (StatusCode, HeaderMap) {
        let (s, _, h) = self
            .req("PUT", &format!("{F}{path}"), h, data.to_vec())
            .await;
        (s, h)
    }

    async fn go(&self, method: &str, path: &str, h: &[(&str, &str)]) -> u16 {
        let r = self.req(method, &format!("{F}{path}"), h, "").await;
        r.0.as_u16()
    }

    /// MOVE or COPY.
    async fn to(&self, method: &str, from: &str, to: &str, overwrite: &str) -> u16 {
        let to = format!("https://cloud.example.com{F}{to}");
        self.go(
            method,
            from,
            &[("destination", &to), ("overwrite", overwrite)],
        )
        .await
    }
}

/// Storage of both kinds: `h` hashed (the root is too), `r` a raw folder.
async fn both(t: &TestApp) -> std::path::PathBuf {
    mount(t, "raw", "r", "raw").await;
    t.ok("POST", "/api/files/mkdir", json!({ "path": "h" }))
        .await;
    t.dir.path().join("local/raw")
}

async fn trash(t: &TestApp) -> Vec<String> {
    let (_, v) = t.get("/api/trash").await;
    let mut l: Vec<String> = v["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| i["name"].as_str().unwrap().to_string())
        .collect();
    l.sort();
    l
}

fn staged(t: &TestApp) -> usize {
    std::fs::read_dir(&t.st.staging).unwrap().count()
}

#[tokio::test]
async fn uploads() {
    let Some(t) = app().await else { return };
    let disk = both(&t).await;
    let p = Phone::new(&t).await;
    // (Several chunks.)
    let photo = pseudo(5 << 20, 1);
    for dir in ["h", "r"] {
        let path = format!("{dir}/p.jpg");
        let (s, h) = p.put(&path, &photo, &[("x-oc-mtime", "1500000000")]).await;
        assert_eq!(s, StatusCode::CREATED, "{dir}");
        assert_eq!(h["x-oc-mtime"], "accepted");
        assert_eq!(h["etag"], h["oc-etag"]);
        assert!(t.download(&path).await == photo);
        let one = p.propfind(&format!("/{path}"), "0").await;
        assert_eq!(one[0].get(DAV, "getetag"), h["etag"].to_str().unwrap());
        assert_eq!(one[0].get(OC, "id"), h["oc-fileid"].to_str().unwrap());
        assert_eq!(
            one[0].get(DAV, "getlastmodified"),
            "Fri, 14 Jul 2017 02:40:00 GMT"
        );
        assert_eq!(one[0].get(OC, "permissions"), "GDNVW");

        // Over it: the same file (its share link too), another version.
        let share = t.ok("POST", "/api/shares", json!({ "path": path })).await;
        let (s, h2) = p.put(&path, b"two", &[("x-oc-mtime", "1500000000")]).await;
        assert_eq!(s, StatusCode::NO_CONTENT);
        assert_eq!(h["oc-fileid"], h2["oc-fileid"]);
        // Same size and date, other content.
        let (_, h3) = p.put(&path, b"owt", &[("x-oc-mtime", "1500000000")]).await;
        assert_ne!(h2["etag"], h3["etag"]);
        assert_eq!(t.download(&path).await, b"owt");
        let (_, l) = t.get("/api/shares").await;
        assert!(l.to_string().contains(share["token"].as_str().unwrap()));

        // With a fraction, as some send it.
        for date in ["1500000000.0", "1500000000.987"] {
            let (_, h) = p.put(&path, b"3", &[("x-oc-mtime", date)]).await;
            assert_eq!(h["x-oc-mtime"], "accepted");
            let one = p.propfind(&format!("/{path}"), "0").await;
            let at = one[0].get(DAV, "getlastmodified");
            assert_eq!(at, "Fri, 14 Jul 2017 02:40:00 GMT");
        }
        // No date, or none that can be: the time of the upload.
        for bad in ["0", "-5", "soon", "1.x", "1500000000.1e3", "99999999999999"] {
            let (s, h) = p.put(&path, b"3", &[("x-oc-mtime", bad)]).await;
            assert_eq!(s, StatusCode::NO_CONTENT);
            assert!(!h.contains_key("x-oc-mtime"), "{bad}");
        }
        // Nothing at all is a file too.
        assert_eq!(p.put(&format!("{dir}/0"), b"", &[]).await.0, 201);
        assert_eq!(t.download(&format!("{dir}/0")).await, b"");
    }
    p.put("r/d.jpg", b"x", &[("x-oc-mtime", "1500000000")])
        .await;
    let on_disk = std::fs::metadata(disk.join("d.jpg")).unwrap();
    let secs = on_disk
        .modified()
        .unwrap()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    assert_eq!(secs, 1_500_000_000);
    assert!(trash(&t).await.is_empty());
    assert_eq!(staged(&t), 0);
}

#[tokio::test]
async fn a_broken_upload_changes_nothing() {
    let Some(t) = app().await else { return };
    both(&t).await;
    let p = Phone::new(&t).await;
    for dir in ["h", "r"] {
        let (old, new) = (format!("{dir}/old"), format!("{dir}/new"));
        p.put(&old, b"old", &[]).await;
        for path in [&old, &new] {
            // Fewer bytes than announced.
            let (s, _) = p.put(path, b"half", &[("content-length", "8")]).await;
            assert_eq!(s, StatusCode::BAD_REQUEST);
            // The connection goes.
            let body = Body::from_stream(futures::stream::iter([
                Ok(Bytes::from_static(b"half")),
                Err(std::io::Error::other("gone")),
            ]));
            let (s, _, _) = p.req("PUT", &format!("{F}{path}"), &[], body).await;
            assert_eq!(s, StatusCode::BAD_REQUEST);
            for sum in [
                "SHA1:0000000000000000000000000000000000000000",
                "md5:00",
                "SHA256:xyz",
                "what",
            ] {
                let (s, _) = p.put(path, b"half", &[("oc-checksum", sum)]).await;
                assert_eq!(s, StatusCode::BAD_REQUEST, "{sum}");
            }
        }
        assert_eq!(t.download(&old).await, b"old");
        assert_eq!(p.go("PROPFIND", &new, &[]).await, 404);
        // A part isn't the whole.
        let part = [("content-range", "bytes 0-1/3")];
        assert_eq!(p.put(&old, b"ol", &part).await.0, 400);
        assert_eq!(t.download(&old).await, b"old");
        for sum in [
            "SHA1:a9993e364706816aba3e25717850c26c9cd0d89d",
            "md5:900150983CD24FB0D6963F7D28E17F72",
            "SHA256:ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad",
            "Adler32:unchecked",
        ] {
            let (s, _) = p.put(&old, b"abc", &[("oc-checksum", sum)]).await;
            assert_eq!(s, StatusCode::NO_CONTENT, "{sum}");
        }
    }
    assert_eq!(staged(&t), 0);
}

#[tokio::test]
async fn only_over_the_version_it_names() {
    let Some(t) = app().await else { return };
    both(&t).await;
    let p = Phone::new(&t).await;
    for dir in ["h", "r"] {
        let path = format!("{dir}/f");
        assert_eq!(p.put(&path, b"0", &[("if-match", "*")]).await.0, 412);
        assert_eq!(p.put(&path, b"0", &[("if-match", "\"x\"")]).await.0, 412);
        let (s, h) = p.put(&path, b"one", &[("if-none-match", "*")]).await;
        assert_eq!(s, StatusCode::CREATED);
        assert_eq!(p.put(&path, b"0", &[("if-none-match", "*")]).await.0, 412);
        assert_eq!(t.download(&path).await, b"one");
        let one = h["etag"].to_str().unwrap();
        let weak = format!("W/{one}");
        assert_eq!(p.put(&path, b"two", &[("if-match", &weak)]).await.0, 204);
        assert_eq!(p.put(&path, b"0", &[("if-match", one)]).await.0, 412);
        assert_eq!(p.go("DELETE", &path, &[("if-match", one)]).await, 412);
        assert_eq!(t.download(&path).await, b"two");
        assert_eq!(p.put(&path, b"three", &[("if-match", "*")]).await.0, 204);
        for h in [
            [("if-match", "x"), ("a", "b")],
            [("if-match", "\"a\", \"b\""), ("a", "b")],
            [("if-none-match", "\"a\""), ("a", "b")],
            [("if-none-match", "*"), ("if-match", "*")],
            [("if-match", "\u{e9}"), ("a", "b")],
        ] {
            assert_eq!(p.put(&path, b"0", &h).await.0, 400, "{h:?}");
        }
        assert_eq!(t.download(&path).await, b"three");
    }
    assert_eq!(staged(&t), 0);
}

/// Of uploads to one name at once, with "only if there is nothing" one wins;
/// without, each is whole.
#[tokio::test]
async fn uploads_at_once() {
    let Some(t) = app().await else { return };
    both(&t).await;
    let p = Phone::new(&t).await;
    for dir in ["h", "r"] {
        let new = format!("{dir}/new");
        let h = [("if-none-match", "*")];
        let all = (0..6u8).map(|i| {
            let (p, new, h) = (&p, &new, &h);
            async move { p.put(new, &[i; 9000], h).await.0.as_u16() }
        });
        let mut s = futures::future::join_all(all).await;
        s.sort();
        assert_eq!(s, [201, 412, 412, 412, 412, 412]);
        let any = format!("{dir}/any");
        let all = (0..6u8).map(|i| {
            let (p, any) = (&p, &any);
            async move { p.put(any, &[i; 9000], &[]).await.0.as_u16() }
        });
        let mut s = futures::future::join_all(all).await;
        s.sort();
        assert_eq!(s, [201, 204, 204, 204, 204, 204]);
        let got = t.download(&any).await;
        assert!(got.len() == 9000 && got.iter().all(|b| *b == got[0]));
    }
}

#[tokio::test]
async fn places_it_cannot_go() {
    let Some(t) = app().await else { return };
    both(&t).await;
    let p = Phone::new(&t).await;
    p.put("h/file", b"f", &[]).await;
    // The root, a mount, a folder.
    assert_eq!(p.put("", b"x", &[]).await.0, 405);
    assert_eq!(p.put("r", b"x", &[]).await.0, 405);
    assert_eq!(p.put("h", b"x", &[]).await.0, 409);
    // A folder that isn't there, or isn't one.
    assert_eq!(p.put("h/no/x", b"x", &[]).await.0, 409);
    assert_eq!(p.put("h/file/x", b"x", &[]).await.0, 409);
    assert_eq!(p.go("PROPFIND", "h/no", &[]).await, 404);
    let make = [("x-nc-webdav-auto-mkcol", "1")];
    for dir in ["h", "r"] {
        assert_eq!(p.put(&format!("{dir}/n/m/x"), b"x", &make).await.0, 201);
        let l = p.propfind(&format!("/{dir}/n"), "1").await;
        assert!(find(&l, "m").is_dir());
    }
    // Someone else's.
    let (s, _, _) = p.req("PUT", "/remote.php/dav/files/eve/x", &[], "x").await;
    assert_eq!(s, StatusCode::NOT_FOUND);
    assert_eq!(p.go("PATCH", "h/file", &[]).await, 405);
}

#[tokio::test]
async fn folders() {
    let Some(t) = app().await else { return };
    both(&t).await;
    let p = Phone::new(&t).await;
    for dir in ["h", "r"] {
        let new = format!("{dir}/new");
        let (s, _, h) = p.req("MKCOL", &format!("{F}{new}/"), &[], "").await;
        assert_eq!(s, StatusCode::CREATED);
        let one = p.propfind(&format!("/{new}"), "0").await;
        assert!(one[0].is_dir());
        assert_eq!(one[0].get(OC, "id"), h["oc-fileid"].to_str().unwrap());
        assert_eq!(one[0].get(OC, "permissions"), "GDNVCK");
        p.put(&format!("{new}/f"), b"f", &[]).await;
        // There already: a folder, a file, a mount, the root.
        for at in [&new, &format!("{new}/f"), "r", ""] {
            assert_eq!(p.go("MKCOL", at, &[]).await, 405, "{at}");
        }
        assert_eq!(p.go("MKCOL", &format!("{dir}/no/x"), &[]).await, 409);
        let (s, _, _) = p.req("MKCOL", &format!("{F}{dir}/what"), &[], "<x/>").await;
        assert_eq!(s, StatusCode::UNSUPPORTED_MEDIA_TYPE);

        // Its ETag is of all that is in it.
        let etag = p.etag(&format!("/{new}")).await;
        assert_eq!(p.go("DELETE", &new, &[("if-match", &etag)]).await, 412);
        assert_eq!(p.go("DELETE", &new, &[]).await, 204);
        assert_eq!(p.go("DELETE", &new, &[]).await, 404);
    }
    assert_eq!(trash(&t).await, ["new", "new"]);
    for at in ["", "r"] {
        assert_eq!(p.go("DELETE", at, &[]).await, 403, "{at:?}");
    }
    let root = p.propfind("", "1").await;
    assert_eq!(root[0].get(OC, "permissions"), "GCK");
    assert_eq!(find(&root, "r").get(OC, "permissions"), "GMNVCK");
}

#[tokio::test]
async fn moves_and_copies() {
    let Some(t) = app().await else { return };
    both(&t).await;
    let p = Phone::new(&t).await;
    // Within each storage, and from one to the other.
    for (a, b) in [("h", "h"), ("r", "r"), ("h", "r"), ("r", "h")] {
        t.ok("POST", "/api/trash/empty", Value::Null).await;
        for d in ["h/1", "h/2", "r/1", "r/2"] {
            p.go("DELETE", d, &[]).await;
            p.go("MKCOL", d, &[]).await;
        }
        let at = |d: &str, n: &str| format!("{d}/{n}");
        let (from, to) = (at(a, "1/ä b.txt"), at(b, "2/c%23.txt"));
        let enc = from.replace("ä b", "%C3%A4%20b");
        p.put(&enc, b"new", &[]).await;
        assert_eq!(p.to("COPY", &enc, &to, "F").await, 201);
        assert_eq!(p.to("COPY", &enc, &to, "F").await, 412);
        assert_eq!(p.to("MOVE", &enc, &to, "f").await, 412);
        p.put(&to, b"old", &[]).await;
        t.ok("POST", "/api/trash/empty", Value::Null).await;
        assert_eq!(p.to("COPY", &enc, &to, "T").await, 204);
        assert_eq!(t.download(&at(b, "2/c#.txt")).await, b"new");
        assert_eq!(t.download(&from).await, b"new");
        // (What was replaced isn't lost.)
        assert_eq!(trash(&t).await, ["c#.txt"]);
        assert_eq!(p.to("MOVE", &enc, &to, "T").await, 204);
        assert_eq!(p.go("PROPFIND", &enc, &[]).await, 404);
        assert_eq!(trash(&t).await, ["c#.txt", "c#.txt"]);

        // Only the letters' case.
        assert_eq!(p.to("MOVE", &to, &at(b, "2/C%23.txt"), "F").await, 201);
        assert_eq!(t.names(&at(b, "2")).await, ["C#.txt"]);

        // Folders, onto nothing and over one another.
        p.put(&at(a, "1/f"), b"f", &[]).await;
        assert_eq!(p.to("MOVE", &at(a, "1"), &at(b, "2"), "F").await, 412);
        assert_eq!(p.to("MOVE", &at(a, "1"), &at(b, "2/in"), "F").await, 201);
        assert_eq!(p.to("COPY", &at(b, "2/in"), &at(b, "3"), "F").await, 201);
        assert_eq!(p.to("MOVE", &at(b, "3"), &at(b, "2"), "T").await, 204);
        // The folder alone.
        let to = format!("{F}{}", at(b, "4"));
        let shallow = [
            ("destination", to.as_str()),
            ("depth", "0"),
            ("overwrite", "T"),
        ];
        assert_eq!(p.go("COPY", &at(b, "2"), &shallow).await, 201);
        assert!(t.names(&at(b, "4")).await.is_empty());
        p.put(&at(b, "4/old"), b"o", &[]).await;
        assert_eq!(p.go("COPY", &at(b, "2"), &shallow).await, 204);
        assert!(t.names(&at(b, "4")).await.is_empty());
        assert_eq!(p.go("DELETE", &at(b, "4"), &[]).await, 204);
        assert_eq!(t.names(&at(b, "2")).await, ["f"]);
    }
    assert_eq!(staged(&t), 0);

    // Photos keep their date wherever they go.
    p.put("h/1.jpg", b"x", &[("x-oc-mtime", "1500000000")])
        .await;
    p.to("COPY", "h/1.jpg", "h/2.jpg", "F").await;
    p.to("MOVE", "h/2.jpg", "r/3.jpg", "F").await;
    p.to("COPY", "r/3.jpg", "r/4.jpg", "F").await;
    p.to("MOVE", "r/4.jpg", "h/5.jpg", "F").await;
    for path in ["/h/1.jpg", "/r/3.jpg", "/h/5.jpg"] {
        let one = p.propfind(path, "0").await;
        let at = one[0].get(DAV, "getlastmodified");
        assert_eq!(at, "Fri, 14 Jul 2017 02:40:00 GMT", "{path}");
    }
}

/// Blobs received so far are kept from GC while the rest arrives.
#[tokio::test]
async fn a_slow_upload_outlives_the_grace_period() {
    let Some(t) = app_with(|c| c.gc_grace_hours = 0).await else {
        return;
    };
    let p = Phone::new(&t).await;
    let data = pseudo(12 << 20, 3);
    let parts: Vec<std::io::Result<Bytes>> = data
        .chunks(1 << 20)
        .map(|c| Ok(Bytes::copy_from_slice(c)))
        .collect();
    let body = Body::from_stream(futures::stream::iter(parts));
    let (s, _, _) = p.req("PUT", &format!("{F}slow"), &[], body).await;
    assert_eq!(s, StatusCode::CREATED);
    assert!(t.download("slow").await == data);
}

/// Dates a web upload may name: each version is told apart, and none makes
/// the file unreadable.
#[tokio::test]
async fn dates_on_raw_storage() {
    let Some(t) = app().await else { return };
    both(&t).await;
    let (m, rel) = strata_server::mounts::resolve(&t.st, 1, "r/f")
        .await
        .unwrap();
    let mut seen = std::collections::HashSet::new();
    for date in [
        "2017-07-14T02:40:00.123Z",
        "2017-07-14T02:40:00.123Z",
        "1901-01-01T00:00:00Z",
        "9000-01-01T00:00:00Z",
        "+12000-01-01T00:00:00Z",
    ] {
        let date: chrono::DateTime<chrono::Utc> = date.parse().unwrap();
        let data: vfs::ByteStream =
            Box::pin(futures::stream::iter([Ok(Bytes::from_static(b"same"))]));
        let how = vfs::How::dated(Some(date));
        let (_, n) = vfs::write_stream_if(&t.st, &m, &rel, data, how, &vfs::Expect::Any)
            .await
            .unwrap();
        assert!(seen.insert(vfs::version(&n)), "{date}");
        let known = date.timestamp() == n.mtime.timestamp();
        assert_eq!(known, date.to_rfc3339().starts_with("2017"), "{date}");
        assert_eq!(t.download("r/f").await, b"same");
    }
    // One whose date can hide a change isn't surely the version it names.
    let whole = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_500_000_000);
    let f = std::fs::File::open(t.dir.path().join("local/raw/f")).unwrap();
    f.set_modified(whole).unwrap();
    let p = Phone::new(&t).await;
    let etag = p.etag("/r/f").await;
    let h = [("if-match", etag.as_str())];
    assert_eq!(p.put("r/f", b"new", &h).await.0, 412);
    assert_eq!(p.go("DELETE", "r/f", &h).await, 412);
    assert_eq!(p.put("r/f", b"new", &[("if-match", "*")]).await.0, 204);

    // "If it is there", checked where it counts.
    for path in ["r/gone", "h/gone"] {
        let (m, rel) = strata_server::mounts::resolve(&t.st, 1, path)
            .await
            .unwrap();
        let data: vfs::ByteStream = Box::pin(futures::stream::iter([Ok(Bytes::from_static(b"x"))]));
        let (how, there) = (vfs::How::dated(None), vfs::Expect::Present);
        let r = vfs::write_stream_if(&t.st, &m, &rel, data, how, &there).await;
        assert!(matches!(r, Err(ApiError::PreconditionFailed(_))));
        assert_eq!(p.go("PROPFIND", path, &[]).await, 404);
    }

    // The folder must be there, checked where it counts.
    for path in ["r/no/f", "h/no/f"] {
        let (m, rel) = strata_server::mounts::resolve(&t.st, 1, path)
            .await
            .unwrap();
        let how = vfs::How {
            mtime: None,
            make_parent: false,
        };
        let data: vfs::ByteStream = Box::pin(futures::stream::iter([Ok(Bytes::from_static(b"x"))]));
        let r = vfs::write_stream_if(&t.st, &m, &rel, data, how, &vfs::Expect::Any).await;
        assert!(matches!(r, Err(ApiError::Conflict(_))));
        let r = vfs::mkdir_if(&t.st, &m, &rel, false).await;
        assert!(matches!(r, Err(ApiError::Conflict(_))));
        assert!(
            !t.names(path.split('/').next().unwrap())
                .await
                .contains(&"no".into())
        );
    }
}

#[tokio::test]
async fn moves_it_refuses() {
    let Some(t) = app().await else { return };
    both(&t).await;
    let p = Phone::new(&t).await;
    p.put("h/f", b"f", &[]).await;
    p.go("MKCOL", "h/d", &[]).await;
    for (from, to, status) in [
        ("h/f", "h/no/f", 409),
        ("h/f", "h/f", 403),
        ("h/f", "", 403),
        ("", "h/x", 403),
        ("h/f", "r", 409),
        ("h/f", "h/d", 409),
        ("h/d", "h/f", 409),
        ("h/d", "h/d/in", 400),
        ("h/none", "h/x", 404),
    ] {
        for method in ["MOVE", "COPY"] {
            assert_eq!(p.to(method, from, to, "T").await, status, "{from} {to}");
        }
    }
    for dest in ["", "http://[", "/remote.php/dav/files/eve/x", "/elsewhere"] {
        let s = p.go("MOVE", "h/f", &[("destination", dest)]).await;
        assert!(s == 400 || s == 403, "{dest}: {s}");
    }
    assert_eq!(p.go("MOVE", "h/f", &[]).await, 400);
    assert_eq!(t.names("h").await, ["d", "f"]);

    // A mount moves, with what is on it.
    p.put("r/x", b"x", &[]).await;
    assert_eq!(p.to("MOVE", "r", "h/disk", "F").await, 201);
    assert_eq!(t.download("h/disk/x").await, b"x");
    // So does a hashed one: its files are only in the database.
    mount(&t, "blobs", "b", "hashed").await;
    p.go("MKCOL", "b/dir", &[]).await;
    p.put("b/y", b"y", &[]).await;
    let to = format!("{F}c");
    let h = [("destination", to.as_str())];
    let (s, _, h) = p.req("MOVE", &format!("{F}b"), &h, "").await;
    assert_eq!(s, StatusCode::CREATED);
    let one = p.propfind("/c", "0").await;
    assert_eq!(one[0].get(OC, "id"), h["oc-fileid"].to_str().unwrap());
    assert_eq!(t.names("c").await, ["dir", "y"]);
    let (m, _) = strata_server::mounts::resolve(&t.st, 1, "c").await.unwrap();
    vfs::scan_dir(&t.st, &m, "").await.unwrap();
    assert_eq!(t.names("c").await, ["dir", "y"]);
    // The folder it is in now can't be deleted under it.
    assert_ne!(p.go("DELETE", "h", &[]).await, 204);
    assert_eq!(t.download("h/disk/x").await, b"x");
}

/// A folder that is moved away while something is uploaded into it stays away.
#[tokio::test]
async fn the_folder_goes_during_an_upload() {
    let Some(t) = app().await else { return };
    both(&t).await;
    let p = Phone::new(&t).await;
    for dir in ["h", "r"] {
        let (trip, italy) = (format!("{dir}/trip"), format!("{dir}/italy"));
        p.go("MKCOL", &trip, &[]).await;
        let (send, rx) = tokio::sync::mpsc::unbounded_channel::<std::io::Result<Bytes>>();
        let body = Body::from_stream(futures::stream::unfold(rx, |mut rx| async {
            rx.recv().await.map(|b| (b, rx))
        }));
        let uri = format!("{F}{trip}/v.mov");
        let upload = p.req("PUT", &uri, &[], body);
        let meanwhile = async {
            send.send(Ok(Bytes::from_static(b"first"))).unwrap();
            // (Received: the upload is past its first checks.)
            tokio::time::sleep(std::time::Duration::from_millis(300)).await;
            assert_eq!(p.to("MOVE", &trip, &italy, "F").await, 201);
            drop(send);
        };
        let ((s, _, _), ()) = tokio::join!(upload, meanwhile);
        assert_eq!(s, StatusCode::CONFLICT);
        assert_eq!(p.go("PROPFIND", &trip, &[]).await, 404);
        assert!(t.names(&italy).await.is_empty());
    }
    assert_eq!(staged(&t), 0);
}

/// Checked again under the lock, where it goes.
#[tokio::test]
async fn deletes_only_the_version_it_names() {
    let Some(t) = app().await else { return };
    both(&t).await;
    let p = Phone::new(&t).await;
    let me = t.ok("GET", "/api/auth/me", Value::Null).await;
    let id = me["id"].as_i64().unwrap();
    for path in ["h/f", "r/f"] {
        let (_, h) = p.put(path, b"one", &[]).await;
        let one = h["etag"].to_str().unwrap().trim_matches('"').to_string();
        let (_, h) = p.put(path, b"two!", &[]).await;
        for to_trash in [true, false] {
            let r = vfs::delete_version(&t.st, id, path, to_trash, Some(&one)).await;
            assert!(matches!(r, Err(ApiError::PreconditionFailed(_))));
        }
        assert_eq!(t.download(path).await, b"two!");
        let two = h["etag"].to_str().unwrap();
        assert_eq!(p.go("DELETE", path, &[("if-match", two)]).await, 204);
    }
    assert_eq!(trash(&t).await, ["f", "f"]);
}

/// Nothing in a folder goes while something in it is being written.
#[tokio::test]
async fn waits_for_what_is_being_written() {
    let Some(t) = app_with(|c| c.busy_wait_ms = 0).await else {
        return;
    };
    let p = Phone::new(&t).await;
    p.go("MKCOL", "d", &[]).await;
    p.put("d/f", b"f", &[]).await;
    let me = t.ok("GET", "/api/auth/me", Value::Null).await;
    let id = me["id"].as_i64().unwrap();
    let key = strata_server::conflicts::key_of(&t.st, id, "d/f")
        .await
        .unwrap();
    let claim = strata_server::conflicts::claim_key(&t.st, key).unwrap();
    assert_eq!(p.put("d/f", b"g", &[]).await.0, 503);
    assert_eq!(p.go("DELETE", "d", &[]).await, 503);
    assert_eq!(p.to("MOVE", "d", "e", "T").await, 503);
    assert_eq!(t.download("d/f").await, b"f");
    drop(claim);
    assert_eq!(p.go("DELETE", "d", &[]).await, 204);
}

#[tokio::test]
async fn storage_that_takes_no_changes() {
    let Some(t) = app().await else { return };
    let disk = both(&t).await;
    let p = Phone::new(&t).await;
    p.put("r/f", b"f", &[]).await;

    // Gone.
    let away = disk.with_extension("away");
    std::fs::rename(&disk, &away).unwrap();
    let id: i64 = sqlx::query_scalar("SELECT id FROM connections WHERE name = 'raw'")
        .fetch_one(&t.st.db)
        .await
        .unwrap();
    for _ in 0..strata_server::health::OFFLINE_AFTER {
        strata_server::health::probe_one(&t.st, id, true, true).await;
    }
    for (method, path) in [("PUT", "r/x"), ("MKCOL", "r/x"), ("DELETE", "r/f")] {
        assert_eq!(p.go(method, path, &[]).await, 503, "{method}");
    }
    assert_eq!(p.to("MOVE", "r/f", "h/f", "T").await, 503);
    let root = p.propfind("", "1").await;
    assert_eq!(find(&root, "r").get(OC, "permissions"), "GM");
    std::fs::rename(&away, &disk).unwrap();
    strata_server::health::probe_one(&t.st, id, true, true).await;
    assert_eq!(p.put("r/f", b"g", &[]).await.0, 204);

    // Read-only.
    use std::os::unix::fs::PermissionsExt;
    let mode = |m| std::fs::set_permissions(&disk, std::fs::Permissions::from_mode(m)).unwrap();
    std::fs::remove_dir(disk.join(".strata-tmp")).unwrap();
    mode(0o555);
    if std::fs::create_dir(disk.join("probe")).is_ok() {
        eprintln!("skipping: permission bits are not enforced (running as root?)");
        return;
    }
    // (Seen by the next check.)
    t.ok("POST", &format!("/api/connections/{id}/probe"), json!({}))
        .await;
    for (method, path) in [("PUT", "r/x"), ("MKCOL", "r/x"), ("DELETE", "r/f")] {
        assert_eq!(p.go(method, path, &[]).await, 403, "{method}");
    }
    assert_eq!(p.to("MOVE", "r/f", "h/f", "T").await, 403);
    let one = p.propfind("/r/f", "0").await;
    assert_eq!(one[0].get(OC, "permissions"), "G");
    mode(0o755);
    assert_eq!(t.download("r/f").await, b"g");
}

/// S3 raw storage: checked before and after the bytes are sent. Needs
/// `STRATA_TEST_S3_ENDPOINT` (see docs/DEVELOPMENT.md).
#[tokio::test]
async fn on_s3() {
    let Some(t) = app().await else { return };
    let Ok(endpoint) = std::env::var("STRATA_TEST_S3_ENDPOINT") else {
        eprintln!("skipping: STRATA_TEST_S3_ENDPOINT not set");
        return;
    };
    let bucket = std::env::var("STRATA_TEST_S3_BUCKET").unwrap_or("strata-test".into());
    let c = t
        .ok(
            "POST",
            "/api/connections",
            json!({ "name": "s3", "config": {
                "kind": "s3",
                "bucket": bucket,
                "root": format!("/nc-{}", rand::random::<u32>()),
                "endpoint": endpoint,
                "region": "us-east-1",
                "access_key_id": "minioadmin",
                "secret_access_key": "minioadmin",
            } }),
        )
        .await;
    t.ok(
        "POST",
        "/api/mounts",
        json!({ "path": "s", "connection_id": c["id"], "base_path": "", "mode": "raw" }),
    )
    .await;
    let p = Phone::new(&t).await;
    p.go("MKCOL", "s/d", &[]).await;
    let big = pseudo(20 << 20, 9);
    let (s, h) = p.put("s/d/v", &big, &[("x-oc-mtime", "1500000000")]).await;
    assert_eq!(s, StatusCode::CREATED);
    // (It can't be told the date.)
    assert!(!h.contains_key("x-oc-mtime"));
    let one = h["etag"].to_str().unwrap();
    assert!(t.download("s/d/v").await == big);
    assert_eq!(p.put("s/no/v", b"x", &[]).await.0, 409);
    assert_eq!(p.put("s/d/v", b"two", &[("if-match", one)]).await.0, 204);
    assert_eq!(p.put("s/d/v", b"x", &[("if-match", one)]).await.0, 412);
    assert_eq!(p.put("s/d/v", b"three", &[]).await.0, 204);

    // A folder other programs made: there only through what is in it.
    let (m, _) = strata_server::mounts::resolve(&t.st, 1, "s").await.unwrap();
    let op = t.st.operator(m.connection_id).await.unwrap();
    op.write("theirs/in/f", "x").await.unwrap();
    assert_eq!(p.propfind("/s/theirs/in", "1").await.len(), 2);
    assert_eq!(p.put("s/theirs/in/g", b"x", &[]).await.0, 201);
    assert_eq!(p.go("MKCOL", "s/theirs", &[]).await, 405);
    assert_eq!(p.go("PROPFIND", "s/their", &[]).await, 404);
    let make = [("x-nc-webdav-auto-mkcol", "1")];
    assert_eq!(p.put("s/n/m/x", b"x", &make).await.0, 201);
    assert_eq!(p.propfind("/s/n/m", "1").await.len(), 2);

    // What changes while the bytes are sent is seen at the end.
    let (m, rel) = strata_server::mounts::resolve(&t.st, 1, "s/d/v")
        .await
        .unwrap();
    let n = vfs::stat(&t.st, &m, &rel).await.unwrap();
    for (expect, other) in [
        (vfs::Expect::Version(vfs::etag_for(&n)), "s/d/v"),
        (vfs::Expect::Absent, "s/d/w"),
    ] {
        let rel = strata_server::mounts::resolve(&t.st, 1, other)
            .await
            .unwrap()
            .1;
        let (p, big) = (&p, big.clone());
        let slow: vfs::ByteStream = Box::pin(
            futures::stream::iter(
                big.chunks(5 << 20)
                    .map(Bytes::copy_from_slice)
                    .collect::<Vec<_>>(),
            )
            .map(Ok),
        );
        let (tx, rx) = tokio::sync::oneshot::channel::<()>();
        let last = futures::stream::once(async move {
            rx.await.unwrap();
            Ok(Bytes::from_static(b"end"))
        });
        let how = vfs::How::dated(None);
        let data: vfs::ByteStream = Box::pin(slow.chain(last));
        let write = vfs::write_stream_if(&t.st, &m, &rel, data, how, &expect);
        let meanwhile = async {
            // (Not held up: no lock is held.)
            tokio::time::sleep(std::time::Duration::from_millis(500)).await;
            let s = p.put(other, b"meanwhile", &[]).await.0;
            assert!(s.is_success());
            tx.send(()).unwrap();
        };
        let (r, ()) = tokio::join!(write, meanwhile);
        assert!(matches!(r, Err(ApiError::PreconditionFailed(_))));
        assert_eq!(t.download(other).await, b"meanwhile");
    }
}
