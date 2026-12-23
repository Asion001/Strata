//! Mounts by outcome: what is refused, what removing a mount twice at once
//! does, the guard that keeps raw and hashed volumes apart (also for
//! connections saved before their location was stored), and rescans.

mod common;

use std::time::Duration;

use axum::http::StatusCode;
use common::*;
use serde_json::{Value, json};

async fn local(t: &TestApp, name: &str) -> i64 {
    t.ok(
        "POST",
        "/api/connections",
        json!({"name": name, "config": {"kind": "local", "path": name}}),
    )
    .await["id"]
        .as_i64()
        .unwrap()
}

async fn mount(t: &TestApp, path: &str, conn: i64, base: &str, mode: &str) -> (StatusCode, Value) {
    t.json(
        "POST",
        "/api/mounts",
        json!({"path": path, "connection_id": conn, "base_path": base, "mode": mode}),
    )
    .await
}

async fn mount_id(t: &TestApp, path: &str) -> i64 {
    let (_, list) = t.get("/api/mounts").await;
    list.as_array()
        .unwrap()
        .iter()
        .find(|m| m["path"] == path)
        .unwrap_or_else(|| panic!("no mount at {path:?}: {list}"))["id"]
        .as_i64()
        .unwrap()
}

/// A connection as saved before its location was stored in its row.
async fn forget_location(t: &TestApp, conn: i64) {
    sqlx::query("UPDATE connections SET storage_id = NULL, storage_folder = NULL WHERE id = $1")
        .bind(conn)
        .execute(&t.st.db)
        .await
        .unwrap();
}

#[tokio::test]
async fn the_root_and_unknown_modes_are_refused() {
    let Some(t) = app().await else { return };
    let c = local(&t, "disk").await;
    let (s, v) = mount(&t, "", c, "", "raw").await;
    assert_eq!(s, StatusCode::BAD_REQUEST, "{v}");
    let (s, v) = mount(&t, "x", c, "", "fast").await;
    assert_eq!(s, StatusCode::BAD_REQUEST, "{v}");
    let (s, v) = mount(&t, "x", c, "", "raw").await;
    assert_eq!(s, StatusCode::OK, "{v}");
    let (s, v) = mount(&t, "x", c, "other", "raw").await;
    assert_eq!(s, StatusCode::CONFLICT, "{v}");
    assert_eq!(v["error"], "something is already mounted there");

    let root = mount_id(&t, "").await;
    let (s, v) = t
        .json("DELETE", &format!("/api/mounts/{root}"), json!(null))
        .await;
    assert_eq!(s, StatusCode::BAD_REQUEST, "{v}");
    let (s, _) = t.json("DELETE", "/api/mounts/999999", json!(null)).await;
    assert_eq!(s, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn removing_a_mount_twice_at_once_removes_it_once() {
    let Some(t) = app().await else { return };
    let c = local(&t, "disk").await;
    assert_eq!(mount(&t, "m", c, "", "raw").await.0, StatusCode::OK);
    let id = mount_id(&t, "m").await;
    let uri = format!("/api/mounts/{id}");
    // Not while another one is inside it.
    let other = local(&t, "other").await;
    assert_eq!(mount(&t, "m/in", other, "", "raw").await.0, StatusCode::OK);
    let (s, v) = t.json("DELETE", &uri, json!(null)).await;
    assert_eq!(s, StatusCode::CONFLICT, "{v}");
    let inner = mount_id(&t, "m/in").await;
    t.ok("DELETE", &format!("/api/mounts/{inner}"), json!(null))
        .await;
    // Both have found the mount by the time either may remove it.
    let (tx, held) = strata_server::mounts::lock_layout(&t.st).await.unwrap();
    let release = async {
        queued(t.st.layout_lock.clone(), 2).await;
        tx.rollback().await.unwrap();
        drop(held);
    };
    let ((a, _), (b, _), ()) = tokio::join!(
        t.json("DELETE", &uri, json!(null)),
        t.json("DELETE", &uri, json!(null)),
        release
    );
    let mut got = [a, b];
    got.sort();
    assert_eq!(got, [StatusCode::OK, StatusCode::NOT_FOUND]);
    // One removal in the user's journal.
    let removed: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM journal WHERE user_id = 1 AND op = 'mount_removed' AND path = 'm'",
    )
    .fetch_one(&t.st.db)
    .await
    .unwrap();
    assert_eq!(removed, 1);
}

#[tokio::test]
async fn raw_and_hashed_stay_apart_also_for_connections_without_a_stored_location() {
    let Some(t) = app().await else { return };
    let disk = local(&t, "disk").await;
    let other = local(&t, "other").await;
    assert_eq!(
        mount(&t, "s1", disk, "store1", "hashed").await.0,
        StatusCode::OK
    );
    assert_eq!(
        mount(&t, "s2", disk, "store2", "hashed").await.0,
        StatusCode::OK
    );
    forget_location(&t, disk).await;
    forget_location(&t, other).await;

    // A raw folder elsewhere is fine (both stores' places are worked out
    // from the connection's settings, once).
    let (s, v) = mount(&t, "elsewhere", other, "", "raw").await;
    assert_eq!(s, StatusCode::OK, "{v}");
    // A raw view over a store, or over a folder that holds one: refused.
    for base in ["store1", ""] {
        let (s, v) = mount(&t, &format!("raw-{base}"), disk, base, "raw").await;
        assert_eq!(s, StatusCode::CONFLICT, "raw over {base:?}: {v}");
    }
    // Mounting worked the location out again and stored it.
    let stored: (Option<String>, Option<String>) =
        sqlx::query_as("SELECT storage_id, storage_folder FROM connections WHERE id = $1")
            .bind(other)
            .fetch_one(&t.st.db)
            .await
            .unwrap();
    assert!(stored.0.is_some() && stored.1.is_some(), "{stored:?}");
}

#[tokio::test]
async fn a_connection_whose_settings_cant_be_read_doesnt_block_other_mounts() {
    let Some(t) = app().await else { return };
    let broken = local(&t, "broken").await;
    let disk = local(&t, "disk").await;
    assert_eq!(
        mount(&t, "vault", broken, "", "hashed").await.0,
        StatusCode::OK
    );
    // Saved before its location was stored, and its settings can't be read
    // now (another key): it can't reach any storage.
    forget_location(&t, broken).await;
    sqlx::query("UPDATE connections SET config_enc = '\\x00'::bytea WHERE id = $1")
        .bind(broken)
        .execute(&t.st.db)
        .await
        .unwrap();
    let (s, v) = mount(&t, "raw", disk, "", "raw").await;
    assert_eq!(s, StatusCode::OK, "{v}");
}

#[tokio::test]
async fn a_rescan_finds_files_added_behind_the_servers_back() {
    let Some(t) = app().await else { return };
    let disk = local(&t, "disk").await;
    assert_eq!(mount(&t, "raw", disk, "", "raw").await.0, StatusCode::OK);
    assert_eq!(
        mount(&t, "vault", disk, "store", "hashed").await.0,
        StatusCode::CONFLICT
    );
    let hashed = local(&t, "hashed").await;
    assert_eq!(
        mount(&t, "vault", hashed, "", "hashed").await.0,
        StatusCode::OK
    );
    t.upload("raw/known.txt", b"known").await;
    std::fs::create_dir_all(t.dir.path().join("local/disk/new")).unwrap();
    std::fs::write(t.dir.path().join("local/disk/new/added.txt"), b"added").unwrap();

    // Not in the server's index of the tree (search, the journal) yet.
    let indexed = || async {
        sqlx::query_scalar::<_, i64>(
            "SELECT count(*) FROM nodes WHERE parent = 'new' AND name = 'added.txt'",
        )
        .fetch_one(&t.st.db)
        .await
        .unwrap()
    };
    assert_eq!(indexed().await, 0);

    let raw = mount_id(&t, "raw").await;
    let v = t
        .ok("POST", &format!("/api/mounts/{raw}/scan"), json!(null))
        .await;
    assert_eq!(v["started"], true);
    let mut seen = false;
    for _ in 0..50 {
        if indexed().await == 1 {
            seen = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(seen, "the rescan didn't index the added file");
    assert!(t.names("raw/new").await.contains(&"added.txt".to_string()));
    assert_eq!(t.download("raw/new/added.txt").await, b"added");

    // A hashed store has nothing to scan.
    let vault = mount_id(&t, "vault").await;
    let v = t
        .ok("POST", &format!("/api/mounts/{vault}/scan"), json!(null))
        .await;
    assert_eq!(v["started"], false);
    // Someone else's mount isn't there.
    let (s, _) = t.json("POST", "/api/mounts/999999/scan", json!(null)).await;
    assert_eq!(s, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn a_rescan_of_storage_that_is_gone_fails_quietly() {
    let Some(t) = app().await else { return };
    let disk = local(&t, "disk").await;
    assert_eq!(mount(&t, "raw", disk, "", "raw").await.0, StatusCode::OK);
    t.upload("raw/a.txt", b"a").await;
    let raw = mount_id(&t, "raw").await;
    std::fs::remove_dir_all(t.dir.path().join("local/disk")).unwrap();
    let v = t
        .ok("POST", &format!("/api/mounts/{raw}/scan"), json!(null))
        .await;
    assert_eq!(v["started"], true);
    // (The scan fails in the background; the server stays up and the mount
    // stays.)
    tokio::time::sleep(Duration::from_millis(300)).await;
    let (s, _) = t.get("/api/mounts").await;
    assert_eq!(s, StatusCode::OK);
    mount_id(&t, "raw").await;
}

#[tokio::test]
async fn a_user_without_a_root_mount_gets_an_error_not_someone_elses_files() {
    let Some(t) = app().await else { return };
    t.upload("mine.txt", b"x").await;
    sqlx::query("DELETE FROM mounts WHERE owner_id = 1 AND path = ''")
        .execute(&t.st.db)
        .await
        .unwrap();
    strata_server::mounts::invalidate(&t.st, 1);
    let (s, _) = t.get("/api/files/list?path=").await;
    assert_eq!(s, StatusCode::INTERNAL_SERVER_ERROR);
}

#[tokio::test]
async fn an_unused_connection_can_be_pointed_elsewhere() {
    let Some(t) = app().await else { return };
    let c = local(&t, "disk").await;
    let v = t
        .ok(
            "PUT",
            &format!("/api/connections/{c}"),
            json!({"name": "disk", "config": {"kind": "local", "path": "elsewhere"}}),
        )
        .await;
    assert_eq!(v["config"]["path"], "elsewhere", "{v}");
    let stored: Option<String> =
        sqlx::query_scalar("SELECT storage_folder FROM connections WHERE id = $1")
            .bind(c)
            .fetch_one(&t.st.db)
            .await
            .unwrap();
    assert!(stored.unwrap().ends_with("elsewhere"));
}
