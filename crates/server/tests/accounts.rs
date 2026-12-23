//! Accounts, connections' settings, share links and uploads: what the API
//! answers to the plain requests, and to the ones it refuses.
mod common;

use axum::http::StatusCode;
use common::*;
use serde_json::{Value, json};
use strata_server::{auth, connections};

const BAD: StatusCode = StatusCode::BAD_REQUEST;

/// The request is refused with `status`, saying `why`.
async fn refused(t: &TestApp, method: &str, uri: &str, body: Value, status: StatusCode, why: &str) {
    let (s, v) = t.json(method, uri, body).await;
    assert_eq!(s, status, "{method} {uri}: {v}");
    assert!(v["error"].as_str().unwrap().contains(why), "{uri}: {v}");
}

#[tokio::test]
async fn signing_out_ends_the_session() {
    let Some(t) = app().await else { return };
    t.ok("GET", "/api/auth/me", json!(null)).await;
    let (s, _, h) = t.raw("POST", "/api/auth/logout", "".into(), &[]).await;
    assert_eq!(s, StatusCode::OK);
    let cookie = h["set-cookie"].to_str().unwrap();
    assert!(cookie.starts_with("strata_session=;") && cookie.contains("Max-Age=0"));
    // (The same cookie sent again is no session.)
    assert_eq!(t.get("/api/auth/me").await.0, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn passwords() {
    let Some(mut t) = app().await else { return };
    let uri = "/api/auth/password";
    let change = |old: &str, new: &str| json!({"old_password": old, "new_password": new});
    refused(
        &t,
        "POST",
        uri,
        change("wrong", "password456"),
        BAD,
        "wrong",
    )
    .await;
    refused(
        &t,
        "POST",
        uri,
        change("password123", "short"),
        BAD,
        "at least 8",
    )
    .await;
    t.ok("POST", uri, change("password123", "password456"))
        .await;
    t.login("admin", "password456").await;
    let nobody = json!({"username": "nobody", "password": "password456"});
    let (s, _) = t.json("POST", "/api/auth/login", nobody).await;
    assert_eq!(s, BAD);
}

#[tokio::test]
async fn admins_manage_users() {
    let Some(mut t) = app().await else { return };
    let users = "/api/admin/users";
    let user = |name: &str| json!({"username": name, "password": "password123", "is_admin": true});
    refused(&t, "POST", users, user("no spaces"), BAD, "username").await;
    let eve = t.ok("POST", users, user("eve")).await["id"].clone();
    let names = t.ok("GET", users, json!(null)).await;
    let names: Vec<_> = names
        .as_array()
        .unwrap()
        .iter()
        .map(|u| &u["username"])
        .collect();
    assert_eq!(names, ["admin", "eve"]);

    let missing = "/api/admin/users/999";
    let pw = json!({"password": "password789"});
    let (s, _) = t.json("POST", &format!("{missing}/password"), pw).await;
    assert_eq!(s, StatusCode::NOT_FOUND);
    assert_eq!(
        t.json("DELETE", missing, json!({})).await.0,
        StatusCode::NOT_FOUND
    );
    refused(
        &t,
        "DELETE",
        "/api/admin/users/1",
        json!({}),
        BAD,
        "yourself",
    )
    .await;
    // The first admin owns the server's storage.
    t.login("eve", "password123").await;
    refused(
        &t,
        "DELETE",
        "/api/admin/users/1",
        json!({}),
        BAD,
        "owns the server storage",
    )
    .await;
    t.login("admin", "password123").await;
    t.ok("DELETE", &format!("{users}/{eve}"), json!({})).await;

    // Every user's own root is on the server's storage.
    sqlx::query("UPDATE connections SET capabilities = '{\"read_only\": true}' WHERE is_default")
        .execute(&t.st.db)
        .await
        .unwrap();
    refused(
        &t,
        "POST",
        users,
        user("late"),
        StatusCode::CONFLICT,
        "read-only",
    )
    .await;
}

#[tokio::test]
async fn the_first_admin_is_made_once_and_only_when_named() {
    let Some(mut t) = app().await else { return };
    let db = t.st.db.clone();
    let count = || async {
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM users")
            .fetch_one(&db)
            .await
            .unwrap()
    };
    auth::bootstrap_admin(&t.st).await.unwrap();
    assert_eq!(count().await, 1);
    // An empty database, and no name for its admin.
    sqlx::query("TRUNCATE users CASCADE")
        .execute(&t.st.db)
        .await
        .unwrap();
    let mut cfg = t.st.cfg.clone();
    cfg.admin_user = None;
    t.st = strata_server::AppState::with_pool(cfg, t.st.db.clone())
        .await
        .unwrap();
    auth::bootstrap_admin(&t.st).await.unwrap();
    assert_eq!(count().await, 0);
}

#[tokio::test]
async fn connection_settings_that_are_refused() {
    let Some(t) = app().await else { return };
    let all = "/api/connections";
    let local = json!({"kind": "local", "path": "disk"});
    let s3 = |key: &str| {
        json!({"kind": "s3", "bucket": "b", "endpoint": "http://127.0.0.1:1",
               "access_key_id": key, "secret_access_key": "s"})
    };
    let with = |name: &str, config: &Value| json!({"name": name, "config": config});
    refused(&t, "POST", all, with(" ", &local), BAD, "name").await;
    refused(&t, "POST", all, with("b", &s3("")), BAD, "access key").await;
    let c = t.ok("POST", all, with("disk", &local)).await;
    let one = format!("{all}/{}", c["id"]);
    refused(
        &t,
        "PUT",
        &one,
        with("disk", &s3("k")),
        BAD,
        "cannot change",
    )
    .await;
    let m = json!({"path": "D", "connection_id": c["id"], "mode": "raw"});
    t.ok("POST", "/api/mounts", m).await;
    refused(
        &t,
        "DELETE",
        &one,
        json!({}),
        StatusCode::CONFLICT,
        "still mounted",
    )
    .await;
    let (s, _) = t.get(&format!("{all}/999")).await;
    assert_eq!(s, StatusCode::NOT_FOUND);
    // Settings saved under another key.
    sqlx::query("UPDATE connections SET config_enc = '\\x00' WHERE name = 'disk'")
        .execute(&t.st.db)
        .await
        .unwrap();
    refused(&t, "PUT", &one, with("disk", &local), BAD, "can't be read").await;
}

#[tokio::test]
async fn locations_are_worked_out_again_at_start() {
    let Some(t) = app().await else { return };
    let locations = || async {
        sqlx::query_scalar::<_, Option<String>>("SELECT storage_id FROM connections ORDER BY id")
            .fetch_all(&t.st.db)
            .await
            .unwrap()
    };
    let before = locations().await;
    assert!(before.len() == 2 && before.iter().all(Option::is_some));
    sqlx::query("UPDATE connections SET storage_id = NULL")
        .execute(&t.st.db)
        .await
        .unwrap();
    // One that can't be read keeps what it had; the others go on.
    sqlx::query("UPDATE connections SET config_enc = '\\x00' WHERE is_default")
        .execute(&t.st.db)
        .await
        .unwrap();
    connections::backfill_locations(&t.st).await;
    assert_eq!(locations().await.iter().flatten().count(), 1);
    // A database that stays away doesn't stop the server from starting.
    t.st.db.close().await;
    connections::backfill_locations(&t.st).await;
}

#[tokio::test]
async fn share_links_are_listed_and_deleted_by_their_owner() {
    let Some(t) = app().await else { return };
    t.upload("d/f", b"shared").await;
    let make = |path: &str| json!({ "path": path });
    let share = t.ok("POST", "/api/shares", make("d/f")).await;
    let public = format!("/api/public/{}", share["token"].as_str().unwrap());
    let list = t.ok("GET", "/api/shares", json!(null)).await;
    assert_eq!(list, json!([share]));
    // No password, so no key to get.
    let unlock = json!({"password": "x"});
    let v = t.ok("POST", &format!("{public}/unlock"), unlock).await;
    assert_eq!(v, json!({ "key": null }));
    // Nothing is below a file; no such share.
    for uri in [&format!("{public}?path=x"), "/api/public/nope"] {
        assert_eq!(t.get(uri).await.0, StatusCode::NOT_FOUND, "{uri}");
    }
    t.ok("DELETE", &format!("/api/shares/{}", share["id"]), json!({}))
        .await;
    assert_eq!(t.get(&public).await.0, StatusCode::NOT_FOUND);
    assert_eq!(t.ok("GET", "/api/shares", json!(null)).await, json!([]));
}

#[tokio::test]
async fn uploads_that_are_refused_or_given_up() {
    let Some(t) = app().await else { return };
    let hash = blake3::hash(b"chunk").to_hex().to_string();
    let up = |size: i64, chunk: i64| json!({"path": "f", "size": size, "chunks": [{"hash": hash, "size": chunk}]});
    let all = "/api/uploads";
    let none = json!({"path": "f", "size": 0, "chunks": []});
    refused(&t, "POST", all, none, BAD, "bad chunk list").await;
    refused(&t, "POST", all, up(1 << 40, 1 << 40), BAD, "too large").await;
    refused(&t, "POST", all, up(6, 5), BAD, "do not add up").await;
    let v = t.ok("POST", all, up(5, 5)).await;
    let one = format!("{all}/{}", v["id"].as_str().unwrap());
    let put = |body: &'static str| {
        let uri = format!("{one}/chunks/{hash}");
        let t = &t;
        async move { t.raw("PUT", &uri, body.into(), &[]).await.0 }
    };
    assert_eq!(put("chunks").await, BAD);
    assert_eq!(put("chunk").await, StatusCode::OK);
    t.ok("DELETE", &one, json!({})).await;
    assert_eq!(t.get(&one).await.0, StatusCode::NOT_FOUND);
    assert!(t.names("").await.is_empty());
}

#[tokio::test]
async fn restoring_beside_a_name_too_long_for_a_suffix() {
    let Some(t) = app().await else { return };
    let name = "n".repeat(250);
    t.upload(&name, b"old").await;
    let gone = json!({"paths": [name]});
    t.ok("POST", "/api/files/delete", gone).await;
    t.upload(&name, b"new").await;
    let trash = t.ok("GET", "/api/trash", json!(null)).await;
    let item = trash["items"].as_array().or(trash.as_array()).unwrap()[0]["id"].clone();
    let uri = format!("/api/trash/{item}/restore");
    refused(
        &t,
        "POST",
        &uri,
        json!({}),
        StatusCode::CONFLICT,
        "too long",
    )
    .await;
    assert_eq!(t.download(&name).await, b"new");
}
