//! Signing in from the official Nextcloud phone apps: Login Flow v2, app
//! passwords, server status and the OCS basics.

mod common;

use axum::body::Body;
use axum::http::{HeaderMap, StatusCode};
use base64::Engine;
use common::{TestApp, app};
use serde_json::{Value, json};

const IOS: &str = "Mozilla/5.0 (iOS) Nextcloud-iOS/33.0.0";

/// A request as an app sends it: no cookie, no X-Strata.
async fn nc(
    t: &TestApp,
    method: &str,
    uri: &str,
    auth: Option<(&str, &str)>,
    body: &str,
) -> (StatusCode, String, HeaderMap) {
    use http_body_util::BodyExt;
    use tower::ServiceExt;
    let mut b = axum::http::Request::builder()
        .method(method)
        .uri(uri)
        .header("host", "cloud.example.com")
        .header("user-agent", IOS)
        .header("content-type", "application/x-www-form-urlencoded");
    if let Some((u, p)) = auth {
        let v = base64::engine::general_purpose::STANDARD.encode(format!("{u}:{p}"));
        b = b.header("authorization", format!("Basic {v}"));
    }
    let resp = t
        .router
        .clone()
        .oneshot(b.body(Body::from(body.to_string())).unwrap())
        .await
        .unwrap();
    let (s, h) = (resp.status(), resp.headers().clone());
    let b = resp.into_body().collect().await.unwrap().to_bytes();
    (s, String::from_utf8_lossy(&b).into_owned(), h)
}

fn parse(s: &str) -> Value {
    serde_json::from_str(s).unwrap_or_else(|e| panic!("{e}: {s}"))
}

/// Start a sign-in: (poll token, page token).
async fn start(t: &TestApp) -> (String, String) {
    let (s, b, _) = nc(t, "POST", "/index.php/login/v2", None, "").await;
    assert_eq!(s, StatusCode::OK, "{b}");
    let v = parse(&b);
    assert_eq!(
        v["poll"]["endpoint"],
        "http://cloud.example.com/login/v2/poll"
    );
    let flow = v["login"]
        .as_str()
        .unwrap()
        .strip_prefix("http://cloud.example.com/login/v2/flow/")
        .unwrap();
    (
        v["poll"]["token"].as_str().unwrap().into(),
        flow.to_string(),
    )
}

async fn poll(t: &TestApp, token: &str) -> (StatusCode, Value) {
    let (s, b, _) = nc(t, "POST", "/login/v2/poll", None, &format!("token={token}")).await;
    (s, parse(&b))
}

/// Allow a sign-in as the test's user.
async fn try_allow(t: &TestApp, flow: &str) -> StatusCode {
    let me = t.ok("GET", "/api/auth/me", Value::Null).await;
    let uri = format!("/api/connect/{flow}");
    t.json("POST", &uri, json!({ "user_id": me["id"] })).await.0
}

async fn allow(t: &TestApp, flow: &str) {
    assert_eq!(try_allow(t, flow).await, StatusCode::OK);
}

/// The whole sign-in as the test's user: the app password.
async fn connect(t: &TestApp) -> String {
    let (p, f) = start(t).await;
    allow(t, &f).await;
    let (s, v) = poll(t, &p).await;
    assert_eq!(s, StatusCode::OK);
    v["appPassword"].as_str().unwrap().to_string()
}

#[tokio::test]
async fn an_app_signs_in_once_the_user_allows_it() {
    let Some(t) = app().await else { return };
    let (p, f) = start(&t).await;
    assert_eq!(poll(&t, &p).await.0, StatusCode::NOT_FOUND);
    // The page the app opens leads to the web app.
    let (s, _, h) = nc(&t, "GET", &format!("/login/v2/flow/{f}"), None, "").await;
    assert_eq!(s, StatusCode::SEE_OTHER);
    assert_eq!(h["location"], format!("/connect?flow={f}"));
    let (s, _, _) = nc(&t, "GET", "/login/v2/flow/no%0d%0ahex", None, "").await;
    assert_eq!(s, StatusCode::NOT_FOUND);

    let info = t.ok("GET", &format!("/api/connect/{f}"), Value::Null).await;
    assert_eq!(info["client"], "Nextcloud for iOS");
    // The poll token allows nothing, the page token collects nothing.
    assert_eq!(try_allow(&t, &p).await, StatusCode::NOT_FOUND);
    allow(&t, &f).await;
    assert_eq!(poll(&t, &f).await.0, StatusCode::NOT_FOUND);
    // Allowed once only.
    assert_eq!(try_allow(&t, &f).await, StatusCode::NOT_FOUND);
    let (s, _) = t
        .json("GET", &format!("/api/connect/{f}"), Value::Null)
        .await;
    assert_eq!(s, StatusCode::NOT_FOUND);

    // (The iOS app sends the token in the query.)
    let uri = format!("/login/v2/poll?token={p}");
    let (s, b, _) = nc(&t, "POST", &uri, None, "").await;
    assert_eq!(s, StatusCode::OK);
    let v = parse(&b);
    assert_eq!(v["loginName"], "admin");
    assert_eq!(v["server"], "http://cloud.example.com");
    let pw = v["appPassword"].as_str().unwrap();
    assert!(pw.len() >= 64);
    assert_eq!(poll(&t, &p).await.0, StatusCode::NOT_FOUND, "only once");
    assert_eq!(try_allow(&t, &f).await, StatusCode::NOT_FOUND);

    let me = "/ocs/v2.php/cloud/user?format=json";
    let (s, b, _) = nc(&t, "GET", me, Some(("admin", pw)), "").await;
    assert_eq!(s, StatusCode::OK, "{b}");
    assert_eq!(parse(&b)["ocs"]["data"]["id"], "admin");
}

#[tokio::test]
async fn allowing_needs_a_signed_in_user_and_the_csrf_header() {
    let Some(mut t) = app().await else { return };
    let (_, f) = start(&t).await;
    let uri = format!("/api/connect/{f}");
    let (s, _, _) = nc(&t, "POST", &uri, None, "").await;
    assert_eq!(s, StatusCode::UNAUTHORIZED);
    // An app password is no session either.
    let pw = connect(&t).await;
    let (s, _, _) = nc(&t, "POST", &uri, Some(("admin", &pw)), "").await;
    assert_eq!(s, StatusCode::UNAUTHORIZED);
    // A cross-site form has the cookie but not the header.
    use tower::ServiceExt;
    let req = axum::http::Request::post(&uri)
        .header("cookie", t.cookie.clone().unwrap())
        .body(Body::empty())
        .unwrap();
    let r = t.router.clone().oneshot(req).await.unwrap();
    assert_eq!(r.status(), StatusCode::FORBIDDEN);
    t.cookie = None;
    assert_eq!(
        t.json("GET", &uri, Value::Null).await.0,
        StatusCode::UNAUTHORIZED
    );
}

#[tokio::test]
async fn an_allowed_sign_in_expires() {
    let Some(t) = app().await else { return };
    let (p, f) = start(&t).await;
    allow(&t, &f).await;
    sqlx::query("UPDATE login_flows SET expires_at = now() - interval '1 second'")
        .execute(&t.st.db)
        .await
        .unwrap();
    assert_eq!(poll(&t, &p).await.0, StatusCode::NOT_FOUND);
    // The next one allowed clears it away.
    let (_, f) = start(&t).await;
    allow(&t, &f).await;
    assert_eq!(flows(&t).await, 1);
}

async fn flows(t: &TestApp) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM login_flows")
        .fetch_one(&t.st.db)
        .await
        .unwrap()
}

#[tokio::test]
async fn strangers_starting_sign_ins_store_nothing() {
    let Some(t) = app().await else { return };
    start(&t).await;
    assert_eq!(flows(&t).await, 0);
}

#[tokio::test]
async fn only_the_user_shown_is_connected() {
    let Some(t) = app().await else { return };
    let (p, f) = start(&t).await;
    let (s, _) = t
        .json(
            "POST",
            &format!("/api/connect/{f}"),
            json!({ "user_id": 999 }),
        )
        .await;
    assert_eq!(s, StatusCode::CONFLICT);
    assert_eq!(poll(&t, &p).await.0, StatusCode::NOT_FOUND);
    allow(&t, &f).await;
}

#[tokio::test]
async fn only_app_passwords_open_the_compatible_api() {
    let Some(t) = app().await else { return };
    let pw = connect(&t).await;
    let me = "/ocs/v1.php/cloud/user?format=json";
    for wrong in [
        None,
        Some(("admin", "password123")), // the account's own password
        Some(("admin", "")),
        Some(("someone", pw.as_str())), // another name
    ] {
        let (s, b, h) = nc(&t, "GET", me, wrong, "").await;
        assert_eq!(s, StatusCode::UNAUTHORIZED, "{wrong:?}");
        assert_eq!(parse(&b)["ocs"]["meta"]["statuscode"], 997);
        assert!(h["www-authenticate"].to_str().unwrap().starts_with("Basic"));
    }
    // Nor the web app's session cookie.
    let (s, _, _) = t.raw("GET", me, Body::empty(), &[]).await;
    assert_eq!(s, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn connected_apps_are_listed_and_revoked() {
    let Some(mut t) = app().await else { return };
    let (a, b) = (connect(&t).await, connect(&t).await);
    let me = "/ocs/v2.php/cloud/user";
    assert!(
        nc(&t, "GET", me, Some(("admin", &a)), "")
            .await
            .0
            .is_success()
    );
    let l = t.ok("GET", "/api/app-passwords", Value::Null).await;
    let l = l.as_array().unwrap();
    assert_eq!(l.len(), 2);
    assert!(l[0]["last_used_at"].is_null() && l[1]["last_used_at"].is_string());
    assert_eq!(l[0]["name"], "Nextcloud for iOS");
    assert!(!format!("{l:?}").contains(&a[..16]), "never the password");
    let id = l[1]["id"].as_i64().unwrap();

    // Someone else neither sees nor revokes them.
    t.ok(
        "POST",
        "/api/admin/users",
        json!({ "username": "bob", "password": "password456" }),
    )
    .await;
    let admin = t.cookie.clone();
    t.login("bob", "password456").await;
    let l = t.ok("GET", "/api/app-passwords", Value::Null).await;
    assert_eq!(l, json!([]));
    let uri = format!("/api/app-passwords/{id}");
    let (s, _) = t.json("DELETE", &uri, Value::Null).await;
    assert_eq!(s, StatusCode::NOT_FOUND);
    t.cookie = admin;
    t.ok("DELETE", &uri, Value::Null).await;
    let (s, _, _) = nc(&t, "GET", me, Some(("admin", &a)), "").await;
    assert_eq!(s, StatusCode::UNAUTHORIZED);

    // An app signs itself out (only itself).
    let c = connect(&t).await;
    let out = "/ocs/v2.php/core/apppassword";
    let (s, _, _) = nc(&t, "DELETE", out, Some(("admin", &c)), "").await;
    assert_eq!(s, StatusCode::OK);
    let (s, _, _) = nc(&t, "DELETE", out, Some(("admin", &c)), "").await;
    assert_eq!(s, StatusCode::UNAUTHORIZED);
    let (s, _, _) = nc(&t, "GET", me, Some(("admin", &b)), "").await;
    assert_eq!(s, StatusCode::OK);
}

#[tokio::test]
async fn an_admin_reset_disconnects_apps() {
    let Some(mut t) = app().await else { return };
    let u = t
        .ok(
            "POST",
            "/api/admin/users",
            json!({ "username": "bob", "password": "password456" }),
        )
        .await;
    let admin = t.cookie.clone();
    t.login("bob", "password456").await;
    let pw = connect(&t).await;
    let (p, f) = start(&t).await;
    allow(&t, &f).await;
    t.cookie = admin;
    let uri = format!("/api/admin/users/{}/password", u["id"]);
    t.ok("POST", &uri, json!({ "password": "password789" }))
        .await;
    let (s, _, _) = nc(&t, "GET", "/ocs/v2.php/cloud/user", Some(("bob", &pw)), "").await;
    assert_eq!(s, StatusCode::UNAUTHORIZED);
    // Nor does a sign-in they had allowed go through any more.
    assert_eq!(poll(&t, &p).await.0, StatusCode::NOT_FOUND);

    // Even one being collected at that very moment (its transaction open).
    let bob = u["id"].as_i64();
    let mut tx = t.st.db.begin().await.unwrap();
    sqlx::query("INSERT INTO login_flows VALUES ('p', $1, 'x', now() + interval '1 hour')")
        .bind(bob)
        .execute(&t.st.db)
        .await
        .unwrap();
    sqlx::query("UPDATE login_flows SET collected = TRUE")
        .execute(&mut *tx)
        .await
        .unwrap();
    sqlx::query("INSERT INTO app_passwords (user_id, name, token_hash) VALUES ($1, 'x', 'h')")
        .bind(bob)
        .execute(&mut *tx)
        .await
        .unwrap();
    let commit = async {
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        tx.commit().await.unwrap();
    };
    let reset = t.ok("POST", &uri, json!({ "password": "password000" }));
    tokio::join!(commit, reset);
    let n: i64 = sqlx::query_scalar("SELECT count(*) FROM app_passwords")
        .fetch_one(&t.st.db)
        .await
        .unwrap();
    assert_eq!(n, 0);
}

#[tokio::test]
async fn allowing_during_a_password_reset_fails() {
    let Some(t) = app().await else { return };
    let (_, f) = start(&t).await;
    // The reset, as far as its deletes: not committed yet.
    let mut tx = t.st.db.begin().await.unwrap();
    for q in [
        "UPDATE users SET password_hash = 'x'",
        "DELETE FROM sessions",
        "DELETE FROM login_flows",
    ] {
        sqlx::query(q).execute(&mut *tx).await.unwrap();
    }
    // Committed once all three requests below wait for it.
    let commit = async {
        for _ in 0..500 {
            let waiting: i64 = sqlx::query_scalar(
                "SELECT count(*) FROM pg_stat_activity
                 WHERE datname = current_database() AND wait_event_type = 'Lock'",
            )
            .fetch_one(&t.st.db)
            .await
            .unwrap();
            if waiting >= 3 {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        tx.commit().await.unwrap();
    };
    // Nor does signing in with, or changing, the old password.
    let login = json!({ "username": "admin", "password": "password123" });
    let change = json!({ "old_password": "password123", "new_password": "password456" });
    let ((), (c, _), s, (l, _)) = tokio::join!(
        commit,
        t.json("POST", "/api/auth/password", change),
        try_allow(&t, &f),
        t.json("POST", "/api/auth/login", login)
    );
    assert_eq!(s, StatusCode::UNAUTHORIZED);
    assert_eq!(l, StatusCode::BAD_REQUEST);
    assert_eq!(c, StatusCode::BAD_REQUEST);
    assert_eq!(flows(&t).await, 0);
}

#[tokio::test]
async fn status_and_ocs_answers() {
    let Some(t) = app().await else { return };
    let (s, b, _) = nc(&t, "GET", "/status.php", None, "").await;
    assert_eq!(s, StatusCode::OK);
    let v = parse(&b);
    assert_eq!(
        (&v["installed"], &v["maintenance"]),
        (&json!(true), &json!(false))
    );
    assert_eq!(v["productname"], "Strata");

    let (s, b, _) = nc(&t, "GET", "/index.php/204", None, "").await;
    assert_eq!((s, b.as_str()), (StatusCode::NO_CONTENT, ""));

    let pw = connect(&t).await;
    let auth = Some(("admin", pw.as_str()));
    let caps = "/ocs/v1.php/cloud/capabilities";
    let (s, b, h) = nc(&t, "GET", caps, None, "").await;
    assert_eq!(s, StatusCode::OK);
    assert!(h["content-type"].to_str().unwrap().contains("xml"));
    assert!(
        b.contains("<statuscode>100</statuscode>") && b.contains("<major>34</major>"),
        "{b}"
    );
    let (s, _, _) = nc(&t, "GET", caps, Some(("admin", "wrong")), "").await;
    assert_eq!(s, StatusCode::UNAUTHORIZED);
    let (s, b, _) = nc(&t, "GET", &format!("{caps}?format=json"), auth, "").await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(
        parse(&b)["ocs"]["data"]["capabilities"]["files"]["undelete"],
        false
    );

    // Used space counts the private folder.
    t.upload("a.txt", b"hello").await;
    let uri = "/ocs/v2.php/cloud/users/admin?format=json";
    let (_, b, _) = nc(&t, "GET", uri, auth, "").await;
    assert_eq!(parse(&b)["ocs"]["data"]["quota"]["used"], 5);

    // (v1 says so in the envelope only.)
    for (uri, http, code) in [
        ("/ocs/v2.php/cloud/users/bob?format=json", 404, 404),
        ("/ocs/v2.php/apps/nope?format=json", 404, 404),
        ("/ocs/v1.php/apps/nope?format=json", 200, 998),
    ] {
        let (s, b, _) = nc(&t, "GET", uri, auth, "").await;
        assert_eq!(s.as_u16(), http, "{uri}");
        assert_eq!(parse(&b)["ocs"]["meta"]["statuscode"], code, "{uri}");
    }
    // Paths of theirs Strata lacks are never the web app's page.
    for uri in [
        "/index.php/apps/x",
        "/remote.php/nope",
        "/ocs/x",
        "/public.php/x",
    ] {
        assert_eq!(
            nc(&t, "GET", uri, auth, "").await.0,
            StatusCode::NOT_FOUND,
            "{uri}"
        );
    }
}

#[tokio::test]
async fn addresses_follow_how_the_site_is_served() {
    let Some(t) = common::app_with(|c| c.cookie_secure = true).await else {
        return;
    };
    let (_, b, _) = nc(&t, "POST", "/login/v2", None, "").await;
    let v = parse(&b);
    assert_eq!(
        v["poll"]["endpoint"],
        "https://cloud.example.com/login/v2/poll"
    );
    // A proxy that calls the server by another name says which one it was.
    let hosts = [
        ("host", "strata:8080"),
        ("x-forwarded-host", "cloud.example.com, inner"),
    ];
    let (_, b, _) = t.raw("POST", "/login/v2", Body::empty(), &hosts).await;
    let v: Value = serde_json::from_slice(&b).unwrap();
    assert_eq!(
        v["poll"]["endpoint"],
        "https://cloud.example.com/login/v2/poll"
    );
    let Some(plain) = app().await else { return };
    let proto = [
        ("host", "cloud.example.com"),
        ("x-forwarded-proto", "https, http"),
    ];
    let (_, b, _) = plain.raw("POST", "/login/v2", Body::empty(), &proto).await;
    let v: Value = serde_json::from_slice(&b).unwrap();
    assert_eq!(
        v["poll"]["endpoint"],
        "https://cloud.example.com/login/v2/poll"
    );
    let (s, _, _) = t
        .raw(
            "POST",
            "/login/v2",
            Body::empty(),
            &[("host", "evil.example/\"x")],
        )
        .await;
    assert_eq!(s, StatusCode::BAD_REQUEST);
}
