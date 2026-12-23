//! File versions on hashed volumes: a write keeps the content it replaces;
//! versions are listed, served, restored and deleted through the API, follow
//! the file through renames, moves and the trash, keep their blobs from GC,
//! and are thinned out by the hourly job.

mod common;

use axum::body::Body;
use axum::http::StatusCode;
use common::*;
use serde_json::{Value, json};
use strata_server::{background, versions};

const BIG: usize = 2 * strata_storage::chunker::SINGLE_BLOB_MAX; // more than one chunk

async fn list(t: &TestApp, path: &str) -> Vec<Value> {
    let (s, v) = t
        .get(&format!("/api/files/versions?path={}", enc(path)))
        .await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(v["supported"], true, "{v}");
    v["versions"].as_array().unwrap().clone()
}

async fn version_bytes(t: &TestApp, path: &str, id: i64) -> (StatusCode, Vec<u8>) {
    let (s, b, _) = t
        .raw(
            "GET",
            &format!("/api/files/versions/{id}/content?path={}", enc(path)),
            Body::empty(),
            &[],
        )
        .await;
    (s, b)
}

async fn restore(t: &TestApp, path: &str, id: i64, if_match: Option<&str>) -> (StatusCode, Value) {
    let extra: Vec<(&str, &str)> = if_match.map(|e| ("if-match", e)).into_iter().collect();
    let (s, b, _) = t
        .raw(
            "POST",
            &format!("/api/files/versions/{id}/restore?path={}", enc(path)),
            Body::empty(),
            &extra,
        )
        .await;
    (s, serde_json::from_slice(&b).unwrap_or(Value::Null))
}

async fn count(t: &TestApp, sql: &str) -> i64 {
    sqlx::query_scalar(sql).fetch_one(&t.st.db).await.unwrap()
}

/// `v` without its `etag` (the file's own, checked to be there).
fn no_etag(mut v: Value) -> Value {
    let tag = v.as_object_mut().unwrap().remove("etag").unwrap();
    assert!(tag.as_str().unwrap().starts_with("\"r3-"), "{tag}");
    v
}
#[tokio::test]
async fn a_save_keeps_what_it_replaced_and_the_same_bytes_keep_nothing() {
    let Some(t) = app().await else { return };
    t.upload("a.txt", b"first").await;
    assert!(list(&t, "a.txt").await.is_empty());
    t.upload_replacing("a.txt", b"second").await;
    let v = list(&t, "a.txt").await;
    assert_eq!(v.len(), 1, "{v:?}");
    assert_eq!(v[0]["size"], 5);
    let id = v[0]["id"].as_str().unwrap().parse::<i64>().unwrap();
    assert_eq!(
        version_bytes(&t, "a.txt", id).await,
        (StatusCode::OK, b"first".to_vec())
    );
    // The version's ETag is the one the content route gave for that content.
    assert!(v[0]["etag"].as_str().unwrap().starts_with('"'), "{v:?}");

    // The same bytes again: nothing new to keep.
    t.upload_replacing("a.txt", b"second").await;
    assert_eq!(list(&t, "a.txt").await.len(), 1);

    // A save from the editor keeps a version too (newest first).
    let (_, _, h) = t
        .raw("GET", "/api/files/content?path=a.txt", Body::empty(), &[])
        .await;
    let etag = h["etag"].to_str().unwrap().to_string();
    let (s, b, _) = t
        .raw(
            "PUT",
            "/api/files/content?path=a.txt",
            Body::from("third"),
            &[("if-match", &etag)],
        )
        .await;
    assert_eq!(s, StatusCode::OK, "{}", String::from_utf8_lossy(&b));
    let v = list(&t, "a.txt").await;
    assert_eq!(v.len(), 2);
    let newest = v[0]["id"].as_str().unwrap().parse::<i64>().unwrap();
    assert_eq!(version_bytes(&t, "a.txt", newest).await.1, b"second");
    assert_eq!(v[0]["etag"], etag.as_str());

    // A byte range of a version.
    let (s, b, h) = t
        .raw(
            "GET",
            &format!("/api/files/versions/{newest}/content?path=a.txt&download=1"),
            Body::empty(),
            &[("range", "bytes=1-3")],
        )
        .await;
    assert_eq!(s, StatusCode::PARTIAL_CONTENT);
    assert_eq!(b, b"eco");
    assert!(
        h["content-disposition"]
            .to_str()
            .unwrap()
            .starts_with("attachment")
    );
}

#[tokio::test]
async fn restoring_makes_the_current_content_a_version() {
    let Some(t) = app().await else { return };
    let one = pseudo(BIG, 1);
    t.upload("big.bin", &one).await;
    t.upload_replacing("big.bin", b"small now").await;
    let id = list(&t, "big.bin").await[0]["id"]
        .as_str()
        .unwrap()
        .parse::<i64>()
        .unwrap();

    // A stale If-Match is refused and changes nothing.
    let (s, _) = restore(&t, "big.bin", id, Some("\"nope\"")).await;
    assert_eq!(s, StatusCode::PRECONDITION_FAILED);
    assert_eq!(t.download("big.bin").await, b"small now");

    let (s, v) = restore(&t, "big.bin", id, None).await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(v["path"], "big.bin");
    assert_eq!(v["size"], BIG as i64);
    assert_eq!(t.download("big.bin").await, one);
    let v = list(&t, "big.bin").await;
    assert_eq!(v.len(), 2, "{v:?}");
    let newest = v[0]["id"].as_str().unwrap().parse::<i64>().unwrap();
    assert_eq!(version_bytes(&t, "big.bin", newest).await.1, b"small now");

    // With the right If-Match it works too.
    let (_, _, h) = t
        .raw("GET", "/api/files/content?path=big.bin", Body::empty(), &[])
        .await;
    let etag = h["etag"].to_str().unwrap().to_string();
    let (s, _) = restore(&t, "big.bin", newest, Some(&etag)).await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(t.download("big.bin").await, b"small now");
}

#[tokio::test]
async fn versions_follow_the_file_and_go_when_it_is_gone_for_good() {
    let Some(t) = app().await else { return };
    t.upload("Docs/a.txt", b"one").await;
    t.upload_replacing("Docs/a.txt", b"two").await;
    t.ok(
        "POST",
        "/api/files/move",
        json!({"from": "Docs/a.txt", "to": "Docs/b.txt"}),
    )
    .await;
    assert_eq!(list(&t, "Docs/b.txt").await.len(), 1);
    t.ok(
        "POST",
        "/api/files/move",
        json!({"from": "Docs", "to": "Moved"}),
    )
    .await;
    let v = list(&t, "Moved/b.txt").await;
    assert_eq!(v.len(), 1);
    let id = v[0]["id"].as_str().unwrap().parse::<i64>().unwrap();

    // Trash and restore: still there.
    let d = t
        .ok("POST", "/api/files/delete", json!({"paths": ["Moved"]}))
        .await;
    let trash_id = d["trash_ids"][0].as_i64().unwrap();
    // (In the trash the versions wait; the prune job leaves them.)
    versions::prune(&t.st).await.unwrap();
    assert_eq!(count(&t, "SELECT count(*) FROM file_versions").await, 1);
    t.ok("POST", &format!("/api/trash/{trash_id}/restore"), json!({}))
        .await;
    assert_eq!(list(&t, "Moved/b.txt").await[0]["id"], id.to_string());

    // A new file at a used name starts without history.
    t.ok(
        "POST",
        "/api/files/delete",
        json!({"paths": ["Moved/b.txt"], "permanent": true}),
    )
    .await;
    t.upload("Moved/b.txt", b"fresh").await;
    assert!(list(&t, "Moved/b.txt").await.is_empty());
    // The old file's versions go with the next prune.
    assert_eq!(versions::prune(&t.st).await.unwrap(), 1);
    assert_eq!(count(&t, "SELECT count(*) FROM file_versions").await, 0);
}

#[tokio::test]
async fn gc_keeps_what_a_version_references_until_it_is_deleted() {
    let Some(t) = app().await else { return };
    let old = pseudo(BIG, 3);
    t.upload("f.bin", &old).await;
    t.upload_replacing("f.bin", b"new").await;
    let id = list(&t, "f.bin").await[0]["id"]
        .as_str()
        .unwrap()
        .parse::<i64>()
        .unwrap();
    sqlx::query("UPDATE blobs SET created_at = now() - interval '3 days'")
        .execute(&t.st.db)
        .await
        .unwrap();
    assert_eq!(background::gc(&t.st, 24).await.unwrap(), 0);
    assert_eq!(version_bytes(&t, "f.bin", id).await.1, old);

    let (s, _, _) = t
        .raw(
            "DELETE",
            &format!("/api/files/versions/{id}?path=f.bin"),
            Body::empty(),
            &[],
        )
        .await;
    assert_eq!(s, StatusCode::OK);
    assert!(list(&t, "f.bin").await.is_empty());
    assert!(background::gc(&t.st, 24).await.unwrap() > 1);
    // Gone twice is 404.
    let (s, _, _) = t
        .raw(
            "DELETE",
            &format!("/api/files/versions/{id}?path=f.bin"),
            Body::empty(),
            &[],
        )
        .await;
    assert_eq!(s, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn a_version_whose_blobs_are_gone_is_not_restored() {
    let Some(t) = app().await else { return };
    t.upload("f.txt", b"old").await;
    t.upload_replacing("f.txt", b"new").await;
    let id = list(&t, "f.txt").await[0]["id"]
        .as_str()
        .unwrap()
        .parse::<i64>()
        .unwrap();
    // As if GC had marked the blob (it never does while a version uses it).
    sqlx::query("UPDATE blobs SET deleting = TRUE WHERE size = 3 AND hash = (SELECT chunks[1] FROM file_versions)")
        .execute(&t.st.db)
        .await
        .unwrap();
    let (s, v) = restore(&t, "f.txt", id, None).await;
    assert_eq!(s, StatusCode::CONFLICT, "{v}");
    assert_eq!(t.download("f.txt").await, b"new");
}

#[tokio::test]
async fn only_this_files_versions_and_only_for_its_users() {
    let Some(mut t) = app().await else { return };
    t.upload("a.txt", b"a1").await;
    t.upload_replacing("a.txt", b"a2").await;
    t.upload("b.txt", b"b1").await;
    let id = list(&t, "a.txt").await[0]["id"]
        .as_str()
        .unwrap()
        .parse::<i64>()
        .unwrap();
    // Another file's version id is not found through this file.
    assert_eq!(
        version_bytes(&t, "b.txt", id).await.0,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        restore(&t, "b.txt", id, None).await.0,
        StatusCode::NOT_FOUND
    );
    // Folders have none; missing files are 404.
    t.ok("POST", "/api/files/mkdir", json!({"path": "Dir"}))
        .await;
    assert_eq!(
        t.get("/api/files/versions?path=Dir").await.0,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        t.get("/api/files/versions?path=nope.txt").await.0,
        StatusCode::NOT_FOUND
    );

    t.ok(
        "POST",
        "/api/admin/users",
        json!({"username": "bob", "password": "bobpassword"}),
    )
    .await;
    t.login("bob", "bobpassword").await;
    assert_eq!(
        t.get("/api/files/versions?path=a.txt").await.0,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        version_bytes(&t, "a.txt", id).await.0,
        StatusCode::NOT_FOUND
    );
    // Bob's own file of the same name doesn't open admin's versions.
    t.upload("a.txt", b"bob").await;
    assert_eq!(
        version_bytes(&t, "a.txt", id).await.0,
        StatusCode::NOT_FOUND
    );
    let (s, _, _) = t
        .raw(
            "DELETE",
            &format!("/api/files/versions/{id}?path=a.txt"),
            Body::empty(),
            &[],
        )
        .await;
    assert_eq!(s, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn raw_folders_say_they_keep_no_versions() {
    let Some(t) = app().await else { return };
    let dir = t.dir.path().join("local").join("plain");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("x.txt"), b"x").unwrap();
    let c = t
        .ok(
            "POST",
            "/api/connections",
            json!({"name": "plain", "config": {"kind": "local", "path": "plain"}}),
        )
        .await;
    t.ok(
        "POST",
        "/api/mounts",
        json!({"path": "Plain", "connection_id": c["id"], "base_path": "", "mode": "raw"}),
    )
    .await;
    let (s, v) = t.get("/api/files/versions?path=Plain/x.txt").await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(
        no_etag(v),
        json!({"versions": [], "supported": false, "keeper": null})
    );
    assert_eq!(
        version_bytes(&t, "Plain/x.txt", 1).await.0,
        StatusCode::NOT_FOUND
    );
    let (s, _, _) = t
        .raw(
            "DELETE",
            "/api/files/versions/1?path=Plain/x.txt",
            Body::empty(),
            &[],
        )
        .await;
    assert_eq!(s, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn the_prune_job_thins_old_versions() {
    let Some(t) = app().await else { return };
    t.upload("n.txt", b"v0").await;
    for i in 1..=5 {
        t.upload_replacing("n.txt", format!("v{i}").as_bytes())
            .await;
    }
    // Pretend they were replaced one a day over five days (all kept), then
    // move the two oldest past the one-year limit.
    sqlx::query(
        "UPDATE file_versions v SET created_at = now() - make_interval(days => r.n::int)
         FROM (SELECT id, row_number() OVER (ORDER BY id) AS n FROM file_versions) r WHERE r.id = v.id",
    )
    .execute(&t.st.db)
    .await
    .unwrap();
    sqlx::query(
        "UPDATE file_versions SET created_at = date_trunc('day', now()) - interval '400 days' + make_interval(mins => id::int % 2)
         WHERE id IN (SELECT id FROM file_versions ORDER BY id LIMIT 2)",
    )
    .execute(&t.st.db)
    .await
    .unwrap();
    // Older than a year: both go with the default limit.
    assert_eq!(versions::prune(&t.st).await.unwrap(), 2);
    assert_eq!(list(&t, "n.txt").await.len(), 3);
}

#[tokio::test]
async fn a_restore_goes_only_into_the_same_file() {
    let Some(t) = app().await else { return };
    t.upload("a.txt", b"a").await;
    t.upload("b.txt", b"b").await;
    let (m, rel) = strata_server::mounts::resolve(&t.st, 1, "a.txt")
        .await
        .unwrap();
    let ids: Vec<(String, i64)> =
        sqlx::query_as("SELECT name, id FROM nodes WHERE NOT is_dir ORDER BY name")
            .fetch_all(&t.st.db)
            .await
            .unwrap();
    let (a, b) = (ids[0].1, ids[1].1);
    let chunks: Vec<Vec<u8>> = sqlx::query_scalar("SELECT unnest(chunks) FROM nodes WHERE id = $1")
        .bind(b)
        .fetch_all(&t.st.db)
        .await
        .unwrap();
    let hashes: Vec<strata_storage::Hash> = chunks
        .iter()
        .map(|c| strata_storage::Hash::from_slice(c).unwrap())
        .collect();
    let write = |id: i64, etag: Option<String>| {
        let (st, m, rel, hashes) = (t.st.clone(), m.clone(), rel.clone(), hashes.clone());
        async move {
            strata_server::vfs::put_hashed_file_if(
                &st,
                &m,
                &rel,
                &hashes,
                &[1],
                strata_server::vfs::How::dated(None),
                &strata_server::vfs::Expect::Node { id, etag },
            )
            .await
        }
    };
    // Another file's id (as if it had been moved here): refused, unchanged.
    let e = write(b, None).await.unwrap_err();
    assert_eq!(e.status(), StatusCode::CONFLICT);
    assert_eq!(t.download("a.txt").await, b"a");
    // A stale ETag: 412.
    let e = write(a, Some("\"x\"".into())).await.unwrap_err();
    assert_eq!(e.status(), StatusCode::PRECONDITION_FAILED);
    // The file itself: written.
    write(a, None).await.unwrap();
    assert_eq!(t.download("a.txt").await, b"b");
    // A file that is gone: refused, and not made again.
    t.ok(
        "POST",
        "/api/files/delete",
        json!({"paths": ["a.txt"], "permanent": true}),
    )
    .await;
    assert!(write(a, None).await.is_err());
    assert!(!t.names("").await.contains(&"a.txt".to_string()));
}

#[tokio::test]
async fn versions_without_a_stored_etag_get_one_from_their_content() {
    let Some(t) = app().await else { return };
    t.upload("e.txt", b"one").await;
    t.upload_replacing("e.txt", b"two").await;
    t.upload_replacing("e.txt", b"six").await;
    let before: Vec<Value> = list(&t, "e.txt").await;
    sqlx::query("UPDATE file_versions SET etag = NULL")
        .execute(&t.st.db)
        .await
        .unwrap();
    let after = list(&t, "e.txt").await;
    assert_eq!(after[0]["etag"], before[0]["etag"]);
    assert_ne!(
        after[0]["etag"], after[1]["etag"],
        "same size, different content"
    );
}
