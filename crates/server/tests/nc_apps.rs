//! What the two phone apps ask for, in the order they do: from the sign-in to
//! the trash. (Written from the client API documentation; the other `nc_*`
//! tests look at each part closely.)

mod common;
mod phone;

use axum::body::Body;
use base64::Engine;
use common::{TestApp, app};
use serde_json::{Value, json};

/// A request: method, address, headers, body, and the status it must get.
type Step<'a> = (&'a str, String, &'a [(&'a str, &'a str)], String, u16);

const PROPS: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<d:propfind xmlns:d="DAV:" xmlns:oc="http://owncloud.org/ns" xmlns:nc="http://nextcloud.org/ns"><d:prop>
<d:getlastmodified/><d:getetag/><d:getcontenttype/><d:resourcetype/><d:quota-available-bytes/>
<d:quota-used-bytes/><d:getcontentlength/><oc:permissions/><oc:id/><oc:fileid/><oc:size/><oc:favorite/>
<oc:checksums/><oc:owner-id/><oc:share-types/><nc:has-preview/><nc:mount-type/><nc:is-encrypted/>
<nc:creation_time/><nc:upload_time/></d:prop></d:propfind>"#;

fn search(href: &str) -> String {
    format!(
        r#"<?xml version="1.0"?><d:searchrequest xmlns:d="DAV:" xmlns:oc="http://owncloud.org/ns"><d:basicsearch>
<d:select><d:prop><d:getetag/><d:getlastmodified/><oc:fileid/></d:prop></d:select>
<d:from><d:scope><d:href>{href}</d:href><d:depth>infinity</d:depth></d:scope></d:from>
<d:orderby><d:order><d:prop><d:getlastmodified/></d:prop><d:descending/></d:order></d:orderby>
<d:where><d:or><d:like><d:prop><d:getcontenttype/></d:prop><d:literal>image/%</d:literal></d:like>
<d:like><d:prop><d:getcontenttype/></d:prop><d:literal>video/%</d:literal></d:like></d:or></d:where>
<d:limit><d:nresults>100</d:nresults></d:limit></d:basicsearch></d:searchrequest>"#
    )
}

const FAVORITE: &str = r#"<?xml version="1.0"?><d:propertyupdate xmlns:d="DAV:" xmlns:oc="http://owncloud.org/ns"><d:set><d:prop><oc:favorite>1</oc:favorite></d:prop></d:set></d:propertyupdate>"#;
const FAVORITES: &str = r#"<?xml version="1.0"?><oc:filter-files xmlns:d="DAV:" xmlns:oc="http://owncloud.org/ns"><d:prop><d:getetag/><oc:fileid/></d:prop><oc:filter-rules><oc:favorite>1</oc:favorite></oc:filter-rules></oc:filter-files>"#;

async fn run(t: &TestApp, ua: &str, auth: Option<&str>, steps: &[Step<'_>]) -> Vec<Vec<u8>> {
    let mut out = Vec::new();
    for (method, uri, headers, body, want) in steps {
        let mut h = vec![("host", "cloud.example.com"), ("user-agent", ua)];
        h.extend(auth.map(|a| ("authorization", a)));
        h.extend(*headers);
        let (s, b, _) = t.raw(method, uri, Body::from(body.clone()), &h).await;
        let text = String::from_utf8_lossy(&b);
        assert_eq!(s.as_u16(), *want, "{ua}: {method} {uri}: {text}");
        out.push(b);
    }
    out
}

/// The sign-in in the browser: what the app sends from then on.
async fn sign_in(t: &TestApp, ua: &str) -> String {
    let none: &[(&str, &str)] = &[];
    let b = run(
        t,
        ua,
        None,
        &[
            ("GET", "/status.php".into(), none, String::new(), 200),
            (
                "POST",
                "/index.php/login/v2".into(),
                none,
                String::new(),
                200,
            ),
        ],
    )
    .await;
    let v: Value = serde_json::from_slice(&b[1]).unwrap();
    let flow = v["login"].as_str().unwrap().rsplit('/').next().unwrap();
    let me = t.ok("GET", "/api/auth/me", Value::Null).await;
    t.ok(
        "POST",
        &format!("/api/connect/{flow}"),
        json!({ "user_id": me["id"] }),
    )
    .await;
    let form: &[(&str, &str)] = &[("content-type", "application/x-www-form-urlencoded")];
    let token = format!("token={}", v["poll"]["token"].as_str().unwrap());
    let poll = ("POST", "/login/v2/poll".into(), form, token, 200);
    let b = run(t, ua, None, &[poll]).await;
    let v: Value = serde_json::from_slice(&b[0]).unwrap();
    let pair = format!("admin:{}", v["appPassword"].as_str().unwrap());
    let pair = base64::engine::general_purpose::STANDARD.encode(pair);
    format!("Basic {pair}")
}

/// One visit of an app whose uploads in parts go below `dav/uploads`.
async fn visit(ua: &str, ocs: &str) {
    let Some(t) = app().await else { return };
    let auth = sign_in(&t, ua).await;
    let none: &[(&str, &str)] = &[];
    let api: &[(&str, &str)] = &[("ocs-apirequest", "true"), ("accept", "application/json")];
    let one: &[(&str, &str)] = &[("depth", "1"), ("content-type", "application/xml")];
    let zero: &[(&str, &str)] = &[("depth", "0"), ("content-type", "application/xml")];
    let xml: &[(&str, &str)] = &[("content-type", "text/xml; charset=utf-8")];
    let photo: &[(&str, &str)] = &[
        ("x-oc-mtime", "1700000000"),
        ("x-oc-ctime", "1700000000"),
        ("oc-total-length", "5"),
        ("content-type", "image/jpeg"),
    ];
    let to: &[(&str, &str)] = &[
        (
            "destination",
            "http://cloud.example.com/remote.php/dav/files/admin/Photos/2026/clip.mp4",
        ),
        ("oc-total-length", "10"),
        ("x-oc-mtime", "1700000100"),
        ("overwrite", "T"),
    ];
    let renamed: &[(&str, &str)] = &[
        (
            "destination",
            "http://cloud.example.com/remote.php/dav/files/admin/Photos/2026/b%20c.jpg",
        ),
        ("overwrite", "F"),
    ];
    let files = |p: &str| format!("/remote.php/dav/files/admin{p}");
    let part = |p: &str| format!("/remote.php/dav/uploads/admin/0f3a9c{p}");
    let e = String::new;
    run(
        &t,
        ua,
        Some(&auth),
        &[
            (
                "GET",
                format!("/ocs/{ocs}.php/cloud/capabilities?format=json"),
                api,
                e(),
                200,
            ),
            (
                "GET",
                format!("/ocs/{ocs}.php/cloud/user?format=json"),
                api,
                e(),
                200,
            ),
            // The start of the tree, then the folder for camera uploads.
            ("PROPFIND", files("/"), zero, PROPS.into(), 207),
            ("PROPFIND", files("/"), one, PROPS.into(), 207),
            ("PROPFIND", files("/Photos"), zero, PROPS.into(), 404),
            ("MKCOL", files("/Photos"), none, e(), 201),
            ("MKCOL", files("/Photos"), none, e(), 405),
            ("MKCOL", files("/Photos/2026"), none, e(), 201),
            (
                "PUT",
                files("/Photos/2026/a.jpg"),
                photo,
                "photo".into(),
                201,
            ),
            (
                "PUT",
                files("/Photos/2026/a.jpg"),
                photo,
                "again".into(),
                204,
            ),
            // A video, in parts.
            ("MKCOL", part(""), to, e(), 201),
            ("PUT", part("/00001"), to, "12345".into(), 201),
            ("PROPFIND", part(""), one, PROPS.into(), 207),
            ("PUT", part("/00002"), to, "67890".into(), 201),
            ("MOVE", part("/.file"), to, e(), 201),
            ("PROPFIND", files("/Photos/2026/"), one, PROPS.into(), 207),
            ("GET", files("/Photos/2026/clip.mp4"), none, e(), 200),
            (
                "GET",
                files("/Photos/2026/clip.mp4"),
                &[("range", "bytes=5-")],
                e(),
                206,
            ),
            // The photos tab, a search, the favorites.
            (
                "SEARCH",
                "/remote.php/dav".into(),
                xml,
                search("/files/admin"),
                207,
            ),
            (
                "PROPPATCH",
                files("/Photos/2026/a.jpg"),
                xml,
                FAVORITE.into(),
                207,
            ),
            ("REPORT", files("/"), xml, FAVORITES.into(), 207),
            ("MOVE", files("/Photos/2026/a.jpg"), renamed, e(), 201),
            ("DELETE", files("/Photos/2026/clip.mp4"), none, e(), 204),
            (
                "PROPFIND",
                "/remote.php/dav/trashbin/admin/trash/".into(),
                one,
                PROPS.into(),
                207,
            ),
            // What isn't here is "not found", and never the web app's page.
            (
                "GET",
                "/ocs/v2.php/apps/notifications/api/v2/notifications?format=json".into(),
                api,
                e(),
                404,
            ),
            (
                "GET",
                format!("/ocs/{ocs}.php/apps/files_sharing/api/v1/shares?format=json"),
                api,
                e(),
                if ocs == "v1" { 200 } else { 404 },
            ),
            ("GET", "/index.php/avatar/admin/128".into(), none, e(), 404),
            // Signing out.
            (
                "DELETE",
                "/ocs/v2.php/core/apppassword".into(),
                api,
                e(),
                200,
            ),
            ("PROPFIND", files("/"), zero, PROPS.into(), 401),
        ],
    )
    .await;
    // The web app sees the same.
    let v = t
        .ok("GET", "/api/files/list?path=Photos/2026", Value::Null)
        .await
        .to_string();
    assert!(v.contains("b c.jpg") && !v.contains("clip.mp4"), "{v}");
}

#[tokio::test]
async fn ios() {
    visit("Mozilla/5.0 (iOS) Nextcloud-iOS/33.0.0", "v2").await;
}

#[tokio::test]
async fn android() {
    visit("Mozilla/5.0 (Android) Nextcloud-android/33.0.0", "v1").await;
}
