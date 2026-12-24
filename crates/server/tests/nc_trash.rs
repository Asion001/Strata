//! The trash, as the official Nextcloud phone apps use it.

mod common;
mod phone;

use axum::http::StatusCode;
use common::{app, app_with};
use phone::{Item, Phone, find, items, mount};
use serde_json::{Value, json};
use strata_nc_compat::dav::{NC, OC};

const T: &str = "/remote.php/dav/trashbin/admin/trash";
const F: &str = "/remote.php/dav/files/admin/";

impl Phone<'_> {
    async fn trash(&self) -> Vec<Item> {
        let (s, b, _) = self.req("PROPFIND", T, &[("depth", "1")], "").await;
        assert_eq!(s, StatusCode::MULTI_STATUS);
        let mut l = items(&b);
        let this = l.remove(0);
        assert!(this.is_dir() && this.href == format!("{T}/"));
        l
    }

    async fn restore(&self, href: &str, to: &str) -> StatusCode {
        self.req("MOVE", href, &[("destination", to)], "").await.0
    }

    async fn drop(&self, path: &str) {
        let uri = format!("{F}{path}");
        assert_eq!(self.req("DELETE", &uri, &[], "").await.0, 204, "{path}");
    }
}

#[tokio::test]
async fn deleted_files() {
    let Some(t) = app().await else { return };
    mount(&t, "raw", "r", "raw").await;
    t.ok("POST", "/api/files/mkdir", json!({ "path": "h/ü d" }))
        .await;
    let p = Phone::new(&t).await;
    for f in ["h/a.jpg", "h/ü d/in", "r/b.txt", "r/keep"] {
        t.upload(f, f.as_bytes()).await;
    }
    assert_eq!(p.trash().await.len(), 0);
    for f in ["h/a.jpg", "h/%C3%BC%20d", "r/b.txt"] {
        p.drop(f).await;
    }
    let l = p.trash().await;
    assert_eq!(l.len(), 3);
    let get = |n: &str, prop: &str| {
        let i = l.iter().find(|i| i.get(NC, "trashbin-filename") == n);
        i.unwrap().get(NC, prop)
    };
    assert_eq!(get("a.jpg", "trashbin-original-location"), "h/a.jpg");
    assert_eq!(get("ü d", "trashbin-original-location"), "h/ü d");
    let at: i64 = get("b.txt", "trashbin-deletion-time").parse().unwrap();
    assert!((chrono::Utc::now().timestamp() - at).abs() < 60);
    let by = |n: &str| {
        let i = l.iter().find(|i| i.get(NC, "trashbin-filename") == n);
        i.unwrap().href.clone()
    };
    assert!(by("ü d").ends_with('/'));
    let (s, b, _) = p.req("PROPFIND", &by("a.jpg"), &[], "").await;
    assert_eq!(s, StatusCode::MULTI_STATUS);
    assert_eq!(items(&b)[0].get(OC, "size"), "7");
    let (_, b, _) = p.req("PROPFIND", T, &[("depth", "0")], "").await;
    assert_eq!(items(&b).len(), 1);

    // Back where it was, whatever name is asked for.
    let restore = "https://x.example/remote.php/dav/trashbin/admin/restore";
    assert_eq!(
        p.restore(&by("a.jpg"), &format!("{restore}/a.jpg")).await,
        201
    );
    assert_eq!(
        p.restore(&by("ü d"), &format!("{restore}/ü 50%ff")).await,
        201
    );
    assert_eq!(p.restore(&by("b.txt"), &format!("{restore}/")).await, 201);
    for f in ["h/a.jpg", "h/ü d/in", "r/b.txt"] {
        assert_eq!(t.download(f).await, f.as_bytes());
    }
    assert_eq!(p.restore(&by("a.jpg"), restore).await, 404);
    assert_eq!(p.trash().await.len(), 0);

    // For good: one, then all.
    for f in ["h/a.jpg", "r/b.txt", "r/keep"] {
        p.drop(f).await;
    }
    let l = p.trash().await;
    let one = l[0].href.clone();
    assert_eq!(p.req("DELETE", &one, &[], "").await.0, 204);
    assert_eq!(p.req("DELETE", &one, &[], "").await.0, 404);
    assert_eq!(p.trash().await.len(), 2);
    assert_eq!(p.req("DELETE", T, &[], "").await.0, 204);
    assert_eq!(p.trash().await.len(), 0);
    let v = t.ok("GET", "/api/trash", Value::Null).await;
    assert_eq!(v["items"].as_array().unwrap().len(), 0);
}

#[tokio::test]
async fn what_it_refuses() {
    let Some(mut t) = app().await else { return };
    let item;
    {
        let p = Phone::new(&t).await;
        for f in ["a", "b"] {
            t.upload(f, b"x").await;
            p.drop(f).await;
        }
        let l = p.trash().await;
        item = find(&l, &l[0].get(strata_nc_compat::dav::DAV, "displayname"))
            .href
            .clone();
        for to in [
            "",
            "http://[",
            "/remote.php/dav/files/admin/x",
            "/remote.php/dav/trashbin/admin/trash/x",
            "/remote.php/dav/trashbin/eve/restore/x",
        ] {
            let s = p.restore(&item, to).await;
            assert!(s.is_client_error(), "{to}: {s}");
        }
        assert_eq!(p.req("MOVE", &item, &[], "").await.0, 400);
        // Another's number under this name.
        let (name, id) = item.rsplit_once(".d").unwrap();
        let other: i64 = l[1].href.rsplit_once(".d").unwrap().1.parse().unwrap();
        for bad in [
            format!("{name}.d{other}"),
            format!("{name}x.d{id}"),
            format!("{name}.d"),
            name.to_string(),
            format!("{item}/in"),
            format!("{T}/%ff.d{id}"),
        ] {
            for method in ["DELETE", "PROPFIND"] {
                let s = p.req(method, &bad, &[], "").await.0;
                assert!(s.is_client_error(), "{bad}: {s}");
            }
        }
        for (method, uri, status) in [
            ("GET", item.as_str(), 405),
            ("PUT", T, 405),
            ("OPTIONS", T, 200),
            ("DELETE", "/remote.php/dav/trashbin/admin/restore", 405),
            ("DELETE", "/remote.php/dav/trashbin/admin", 404),
        ] {
            assert_eq!(
                p.req(method, uri, &[], "").await.0,
                status,
                "{method} {uri}"
            );
        }
        assert_eq!(p.trash().await.len(), 2);
    }
    // Nobody else's.
    let eve = json!({ "username": "eve", "password": "password123", "is_admin": false });
    t.ok("POST", "/api/admin/users", eve).await;
    t.login("eve", "password123").await;
    let eve = Phone::new(&t).await;
    let own = item.replace("/admin/", "/eve/");
    for uri in [T, item.as_str(), own.as_str()] {
        assert_eq!(eve.req("DELETE", uri, &[], "").await.0, 404, "{uri}");
    }
}

/// Storage that is away keeps its items.
#[tokio::test]
async fn emptied_in_part() {
    let Some(t) = app().await else { return };
    mount(&t, "raw", "r", "raw").await;
    let p = Phone::new(&t).await;
    for f in ["a", "r/b"] {
        t.upload(f, b"x").await;
        p.drop(f).await;
    }
    let disk = t.dir.path().join("local");
    let away = t.dir.path().join("away");
    std::fs::rename(&disk, &away).unwrap();
    assert_eq!(p.req("DELETE", T, &[], "").await.0, 503);
    std::fs::rename(&away, &disk).unwrap();
    let l = p.trash().await;
    assert_eq!(l.len(), 1);
    assert_eq!(l[0].get(NC, "trashbin-original-location"), "r/b");
}

#[tokio::test]
async fn told_to_the_app() {
    for (days, can) in [(30, true), (0, false)] {
        let Some(t) = app_with(|c| c.trash_days = days).await else {
            return;
        };
        let p = Phone::new(&t).await;
        let uri = "/ocs/v2.php/cloud/capabilities?format=json";
        let (_, b, _) = p.req("GET", uri, &[], "").await;
        let v: Value = serde_json::from_slice(&b).unwrap();
        assert_eq!(v["ocs"]["data"]["capabilities"]["files"]["undelete"], can);
    }
}
