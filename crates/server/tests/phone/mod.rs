//! A phone app, for the tests of what they use.
#![allow(dead_code)]

use axum::body::Body;
use axum::http::{HeaderMap, StatusCode};
use base64::Engine;
use serde_json::{Value, json};
use strata_nc_compat::dav::DAV;
use strata_nc_compat::xml::{Element, parse};

use crate::common::TestApp;

/// An app signed in as the test's user.
pub struct Phone<'a> {
    pub t: &'a TestApp,
    pub auth: String,
}

impl<'a> Phone<'a> {
    pub async fn new(t: &'a TestApp) -> Self {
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

    pub async fn req(
        &self,
        method: &str,
        uri: &str,
        headers: &[(&str, &str)],
        body: impl Into<Body>,
    ) -> (StatusCode, Vec<u8>, HeaderMap) {
        let mut h = vec![("authorization", self.auth.as_str())];
        h.extend(headers);
        self.t.raw(method, uri, body.into(), &h).await
    }

    /// The responses of a PROPFIND for everything.
    pub async fn propfind(&self, path: &str, depth: &str) -> Vec<Item> {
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

    pub async fn etag(&self, path: &str) -> String {
        self.propfind(path, "0").await[0].get(DAV, "getetag")
    }
}

pub struct Item {
    pub href: String,
    pub prop: Element,
}

impl Item {
    pub fn get(&self, ns: &str, name: &str) -> String {
        let p = self.prop.child(ns, name);
        p.unwrap_or_else(|| panic!("{name}: {:?}", self.prop))
            .text
            .clone()
    }
    pub fn is_dir(&self) -> bool {
        let t = self.prop.child(DAV, "resourcetype").unwrap();
        t.child(DAV, "collection").is_some()
    }
}

pub fn items(body: &[u8]) -> Vec<Item> {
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

pub fn find<'a>(l: &'a [Item], name: &str) -> &'a Item {
    l.iter()
        .find(|i| i.get(DAV, "displayname") == name)
        .unwrap_or_else(|| panic!("no {name}"))
}

/// A second connection (a local folder), mounted.
pub async fn mount(t: &TestApp, dir: &str, path: &str, mode: &str) -> i64 {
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
