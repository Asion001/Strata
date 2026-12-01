//! Garbage collection of hashed volumes (`background::gc`), by outcome: what
//! is left in the database and on the backend after each step, after a crash
//! between the steps, when a blob is wanted again mid-way, when deleting the
//! object fails, and when one volume's storage is gone.

mod common;

use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use common::*;
use serde_json::json;
use strata_server::background;

const BIG: usize = 2 * strata_storage::chunker::SINGLE_BLOB_MAX; // more than one chunk

/// The home folder's (hashed) volume: id, connection, base path.
async fn home(t: &TestApp) -> (i64, i64, String) {
    sqlx::query_as(
        "SELECT v.id, v.connection_id, v.base_path FROM mounts m JOIN volumes v ON v.id = m.volume_id
         WHERE m.owner_id = 1 AND m.path = ''",
    )
    .fetch_one(&t.st.db)
    .await
    .unwrap()
}

/// Every blob row of a volume: hash -> deleting.
async fn blobs(t: &TestApp, vid: i64) -> Vec<(Vec<u8>, bool)> {
    sqlx::query_as("SELECT hash, deleting FROM blobs WHERE volume_id = $1 ORDER BY hash")
        .bind(vid)
        .fetch_all(&t.st.db)
        .await
        .unwrap()
}

/// The chunk hashes a file of the home folder references.
async fn chunks_of(t: &TestApp, name: &str) -> Vec<Vec<u8>> {
    sqlx::query_scalar("SELECT unnest(chunks) FROM nodes WHERE name = $1")
        .bind(name)
        .fetch_all(&t.st.db)
        .await
        .unwrap()
}

/// Where a blob's object is on disk (the test's whole temp dir is searched).
fn on_disk(t: &TestApp, hash: &[u8]) -> Option<PathBuf> {
    fn walk(p: &Path, name: &str) -> Option<PathBuf> {
        for e in std::fs::read_dir(p).ok()?.flatten() {
            let path = e.path();
            if path.is_dir() {
                if let Some(f) = walk(&path, name) {
                    return Some(f);
                }
            } else if path
                .file_name()
                .is_some_and(|n| n.to_string_lossy() == name)
            {
                return Some(path);
            }
        }
        None
    }
    walk(t.dir.path(), &hex::encode(hash))
}

/// Blobs older than any grace period used here.
async fn age_blobs(t: &TestApp) {
    sqlx::query("UPDATE blobs SET created_at = now() - interval '3 days'")
        .execute(&t.st.db)
        .await
        .unwrap();
}

async fn delete_for_good(t: &TestApp, path: &str) {
    t.ok(
        "POST",
        "/api/files/delete",
        json!({"paths": [path], "permanent": true}),
    )
    .await;
}

#[tokio::test]
async fn unreferenced_old_blobs_go_from_db_and_disk_and_the_rest_stays() {
    let Some(t) = app().await else { return };
    let (vid, ..) = home(&t).await;
    t.upload("gone.bin", &pseudo(BIG, 1)).await;
    t.upload("kept.bin", &pseudo(BIG, 2)).await;
    let gone = chunks_of(&t, "gone.bin").await;
    let kept = chunks_of(&t, "kept.bin").await;
    assert!(gone.len() > 1 && kept.len() > 1);
    delete_for_good(&t, "gone.bin").await;

    // Within the grace period nothing goes.
    assert_eq!(background::gc(&t.st, 24).await.unwrap(), 0);
    assert!(gone.iter().all(|h| on_disk(&t, h).is_some()));

    age_blobs(&t).await;
    assert_eq!(background::gc(&t.st, 24).await.unwrap(), gone.len());
    let left: Vec<Vec<u8>> = blobs(&t, vid).await.into_iter().map(|(h, _)| h).collect();
    for h in &gone {
        assert!(!left.contains(h), "collected blob still in the database");
        assert!(on_disk(&t, h).is_none(), "collected blob still on disk");
    }
    for h in &kept {
        assert!(
            left.contains(h) && on_disk(&t, h).is_some(),
            "a referenced blob went"
        );
    }
    assert_eq!(t.download("kept.bin").await, pseudo(BIG, 2));
}

#[tokio::test]
async fn a_crash_after_marking_is_finished_by_the_next_run() {
    let Some(t) = app().await else { return };
    let (vid, ..) = home(&t).await;
    t.upload("a.bin", &pseudo(1000, 3)).await;
    let [h] = chunks_of(&t, "a.bin").await.try_into().unwrap();
    delete_for_good(&t, "a.bin").await;
    age_blobs(&t).await;

    // Step 1 only, then the process dies.
    assert_eq!(
        background::mark(&t.st, vid, 24).await.unwrap(),
        vec![h.clone()]
    );
    assert_eq!(blobs(&t, vid).await, vec![(h.clone(), true)]);
    assert!(
        on_disk(&t, &h).is_some(),
        "marking must not delete anything"
    );

    // The next run marks it again and finishes.
    assert_eq!(background::gc(&t.st, 24).await.unwrap(), 1);
    assert!(blobs(&t, vid).await.is_empty());
    assert!(on_disk(&t, &h).is_none());
}

#[tokio::test]
async fn a_blob_written_again_between_the_steps_stays() {
    let Some(t) = app().await else { return };
    let (vid, cid, base) = home(&t).await;
    t.upload("a.bin", &pseudo(1000, 4)).await;
    let [h] = chunks_of(&t, "a.bin").await.try_into().unwrap();
    delete_for_good(&t, "a.bin").await;
    age_blobs(&t).await;

    let marked = background::mark(&t.st, vid, 24).await.unwrap();
    // The same bytes are uploaded again while GC is between its steps: the
    // writer finds the row `deleting`, writes the object and clears the flag.
    t.upload("again.bin", &pseudo(1000, 4)).await;
    assert_eq!(blobs(&t, vid).await, vec![(h.clone(), false)]);

    assert_eq!(
        background::sweep(&t.st, vid, cid, &base, 24, marked)
            .await
            .unwrap(),
        0
    );
    assert_eq!(blobs(&t, vid).await, vec![(h.clone(), false)]);
    assert!(on_disk(&t, &h).is_some());
    assert_eq!(t.download("again.bin").await, pseudo(1000, 4));
}

#[tokio::test]
async fn a_marked_blob_that_got_referenced_keeps_its_object_and_loses_the_flag() {
    let Some(t) = app().await else { return };
    let (vid, cid, base) = home(&t).await;
    t.upload("a.bin", &pseudo(1000, 5)).await;
    let [h] = chunks_of(&t, "a.bin").await.try_into().unwrap();
    // Taken out of the tree without the API (the node row is kept aside),
    // so the blob is unreferenced and old.
    let node: (String, i64, Vec<u8>, i64) = sqlx::query_as(
        "DELETE FROM nodes WHERE name = 'a.bin' RETURNING parent, size, content_hash, volume_id",
    )
    .fetch_one(&t.st.db)
    .await
    .unwrap();
    age_blobs(&t).await;
    let marked = background::mark(&t.st, vid, 24).await.unwrap();
    assert_eq!(marked, vec![h.clone()]);

    // Between the steps a file comes to reference it (its object is there).
    sqlx::query(
        "INSERT INTO nodes (volume_id, parent, name, is_dir, size, content_hash, chunks, chunk_sizes, etag)
         VALUES ($1, $2, 'back.bin', FALSE, $3, $4, ARRAY[$5::bytea], ARRAY[$3], 'e')",
    )
    .bind(node.3)
    .bind(&node.0)
    .bind(node.1)
    .bind(&node.2)
    .bind(&h)
    .execute(&t.st.db)
    .await
    .unwrap();

    // The sweep sees it wanted, and clears the flag (the object is there).
    assert_eq!(
        background::sweep(&t.st, vid, cid, &base, 24, marked)
            .await
            .unwrap(),
        0
    );
    assert_eq!(blobs(&t, vid).await, vec![(h.clone(), false)]);
    assert_eq!(t.download("back.bin").await, pseudo(1000, 5));
}

#[tokio::test]
async fn a_wanted_blob_whose_object_is_gone_keeps_the_flag_for_the_next_writer() {
    let Some(t) = app().await else { return };
    let (vid, cid, base) = home(&t).await;
    t.upload("a.bin", &pseudo(1000, 6)).await;
    let [h] = chunks_of(&t, "a.bin").await.try_into().unwrap();
    delete_for_good(&t, "a.bin").await;
    age_blobs(&t).await;
    let marked = background::mark(&t.st, vid, 24).await.unwrap();
    // An earlier delete got as far as the object, then a reference arrived.
    std::fs::remove_file(on_disk(&t, &h).unwrap()).unwrap();
    sqlx::query("UPDATE blobs SET created_at = now() WHERE hash = $1")
        .bind(&h)
        .execute(&t.st.db)
        .await
        .unwrap();

    assert_eq!(
        background::sweep(&t.st, vid, cid, &base, 24, marked)
            .await
            .unwrap(),
        0
    );
    // Still flagged: a write of those bytes must put the object back.
    assert_eq!(blobs(&t, vid).await, vec![(h.clone(), true)]);
    t.upload("again.bin", &pseudo(1000, 6)).await;
    assert_eq!(blobs(&t, vid).await, vec![(h.clone(), false)]);
    assert!(on_disk(&t, &h).is_some());
    assert_eq!(t.download("again.bin").await, pseudo(1000, 6));
}

#[cfg(unix)]
#[tokio::test]
async fn an_object_that_cannot_be_deleted_keeps_its_row_for_the_next_run() {
    use std::os::unix::fs::PermissionsExt;
    let Some(t) = app().await else { return };
    let (vid, ..) = home(&t).await;
    t.upload("a.bin", &pseudo(1000, 7)).await;
    let [h] = chunks_of(&t, "a.bin").await.try_into().unwrap();
    delete_for_good(&t, "a.bin").await;
    age_blobs(&t).await;
    let file = on_disk(&t, &h).unwrap();
    let dir = file.parent().unwrap().to_path_buf();
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o555)).unwrap();
    if std::fs::File::create(dir.join("probe")).is_ok() {
        // (Running as root: permissions don't stop deletes.)
        let _ = std::fs::remove_file(dir.join("probe"));
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755)).unwrap();
        return;
    }

    assert_eq!(background::gc(&t.st, 24).await.unwrap(), 0);
    assert_eq!(
        blobs(&t, vid).await,
        vec![(h.clone(), true)],
        "the row must stay"
    );
    assert!(file.exists());

    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755)).unwrap();
    assert_eq!(background::gc(&t.st, 24).await.unwrap(), 1);
    assert!(blobs(&t, vid).await.is_empty() && !file.exists());
}

#[tokio::test]
async fn a_volume_whose_storage_is_gone_fails_alone_and_loses_nothing() {
    let Some(t) = app().await else { return };
    let (home_vid, ..) = home(&t).await;
    let c = t
        .ok(
            "POST",
            "/api/connections",
            json!({"name": "disk", "config": {"kind": "local", "path": "disk"}}),
        )
        .await;
    t.ok(
        "POST",
        "/api/mounts",
        json!({"path": "vault", "connection_id": c["id"], "base_path": "", "mode": "hashed"}),
    )
    .await;
    t.upload("vault/a.bin", &pseudo(1000, 8)).await;
    t.upload("h.bin", &pseudo(1000, 9)).await;
    let vault_hash = chunks_of(&t, "a.bin").await;
    let home_hash = chunks_of(&t, "h.bin").await;
    delete_for_good(&t, "vault/a.bin").await;
    delete_for_good(&t, "h.bin").await;
    age_blobs(&t).await;

    // The disk behind the vault is unmounted.
    let disk = t.dir.path().join("local/disk");
    let away = t.dir.path().join("local/disk-away");
    std::fs::rename(&disk, &away).unwrap();
    // The home folder is still collected.
    assert_eq!(background::gc(&t.st, 24).await.unwrap(), 1);
    assert!(blobs(&t, home_vid).await.is_empty());
    assert!(on_disk(&t, &home_hash[0]).is_none());
    // Nothing of the vault went: its object is on the disk, its row kept.
    let vault_vid: i64 = sqlx::query_scalar("SELECT volume_id FROM mounts WHERE path = 'vault'")
        .fetch_one(&t.st.db)
        .await
        .unwrap();
    // (Not even marked: unreachable storage is left alone.)
    assert_eq!(
        blobs(&t, vault_vid).await,
        vec![(vault_hash[0].clone(), false)]
    );
    assert!(on_disk(&t, &vault_hash[0]).is_some());

    // Back again: the next run collects it.
    std::fs::rename(&away, &disk).unwrap();
    assert_eq!(background::gc(&t.st, 24).await.unwrap(), 1);
    assert!(blobs(&t, vault_vid).await.is_empty());
    assert!(on_disk(&t, &vault_hash[0]).is_none());
}

#[tokio::test]
async fn expired_uploads_free_their_chunks() {
    let Some(t) = app().await else { return };
    let (vid, ..) = home(&t).await;
    // An upload that stored its chunk and was never committed.
    let data = pseudo(1000, 10);
    let h = blake3::hash(&data).to_hex().to_string();
    let up = t
        .ok(
            "POST",
            "/api/uploads",
            json!({"path": "never.bin", "size": 1000, "chunks": [{"hash": h, "size": 1000}]}),
        )
        .await;
    let id = up["id"].as_str().unwrap();
    let (s, _, _) = t
        .raw(
            "PUT",
            &format!("/api/uploads/{id}/chunks/{h}"),
            axum::body::Body::from(data),
            &[],
        )
        .await;
    assert!(s.is_success());
    age_blobs(&t).await;
    // Still pending: its chunk is kept.
    assert_eq!(background::gc(&t.st, 24).await.unwrap(), 0);
    assert_eq!(blobs(&t, vid).await.len(), 1);

    // Two days old: the upload goes, then its chunk.
    sqlx::query("UPDATE uploads SET created_at = now() - interval '3 days'")
        .execute(&t.st.db)
        .await
        .unwrap();
    assert_eq!(background::gc(&t.st, 24).await.unwrap(), 1);
    let pending: i64 = sqlx::query_scalar("SELECT count(*) FROM uploads")
        .fetch_one(&t.st.db)
        .await
        .unwrap();
    assert_eq!(pending, 0);
    assert!(blobs(&t, vid).await.is_empty());
}

/// A file with its modification time `age` ago.
fn file_aged(p: &Path, age: Duration) {
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    let f = std::fs::File::create(p).unwrap();
    f.set_modified(SystemTime::now() - age).unwrap();
}

#[tokio::test]
async fn old_staging_and_interrupted_write_files_are_cleaned() {
    let Some(t) = app().await else { return };
    t.ok(
        "POST",
        "/api/connections",
        json!({"name": "disk", "config": {"kind": "local", "path": "disk"}}),
    )
    .await;
    let day = Duration::from_secs(86400);
    let staging = t.st.staging.clone();
    let tmp = t
        .dir
        .path()
        .join("local/disk")
        .join(strata_storage::backend::ATOMIC_TMP_DIR);
    // Staged chunks: kept two days. Atomic-write leftovers: kept one day.
    file_aged(&staging.join("up1/old"), 3 * day);
    file_aged(&staging.join("up2/new"), Duration::ZERO);
    file_aged(&tmp.join("old.tmp"), 2 * day);
    file_aged(&tmp.join("new.tmp"), Duration::from_secs(60));
    // A local connection whose settings can't be read (say, encrypted under
    // another key) is skipped; the run still cleans the others.
    let broken = t
        .ok(
            "POST",
            "/api/connections",
            json!({"name": "broken", "config": {"kind": "local", "path": "broken"}}),
        )
        .await;
    sqlx::query("UPDATE connections SET config_enc = '\\x00'::bytea WHERE id = $1")
        .bind(broken["id"].as_i64().unwrap())
        .execute(&t.st.db)
        .await
        .unwrap();

    background::gc(&t.st, 24).await.unwrap();
    assert!(!staging.join("up1/old").exists());
    assert!(!staging.join("up1").exists(), "an emptied folder goes too");
    assert!(staging.join("up2/new").exists());
    assert!(!tmp.join("old.tmp").exists());
    assert!(tmp.join("new.tmp").exists());
}

#[tokio::test]
async fn the_hourly_run_collects() {
    let Some(t) = app().await else { return };
    let (vid, ..) = home(&t).await;
    t.upload("a.bin", &pseudo(1000, 11)).await;
    delete_for_good(&t, "a.bin").await;
    age_blobs(&t).await; // (past the configured 24 hours)
    // The hourly loop's first run starts at once.
    background::spawn(t.st.clone());
    for _ in 0..100 {
        if blobs(&t, vid).await.is_empty() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    panic!("the hourly run didn't collect the blob");
}
