//! `vfs` where the storage misbehaves or changes under it: errors at any
//! step, other programs writing between two steps, listings without times,
//! backends that can't read ranges.
mod common;
#[path = "common/hook.rs"]
mod hook;

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use axum::http::StatusCode;
use bytes::Bytes;
use common::*;
use futures::StreamExt;
use hook::{Hook, Hooked, at, broken, failing, hook};
use opendal::{Error, ErrorKind};
use serde_json::json;
use strata_server::error::ApiError;
use strata_server::mounts::{self, Mount};
use strata_server::vfs::{self, Expect};
use strata_storage::Hash;

// ------------------------------------------------------------- helpers

/// A raw mount "D" of the local folder "disk", and that folder.
async fn disk(t: &TestApp) -> (Mount, std::path::PathBuf) {
    let v = t
        .ok(
            "POST",
            "/api/connections",
            json!({"name": "Disk", "config": {"kind": "local", "path": "disk"}}),
        )
        .await;
    let c = v["id"].as_i64().unwrap();
    t.ok(
        "POST",
        "/api/mounts",
        json!({"path": "D", "connection_id": c, "mode": "raw"}),
    )
    .await;
    (at_path(t, "D").await, t.dir.path().join("local/disk"))
}

async fn at_path(t: &TestApp, path: &str) -> Mount {
    let all = mounts::user_mounts(&t.st, 1).await.unwrap();
    all.iter().find(|m| m.path == path).unwrap().clone()
}

fn bytes(parts: Vec<std::io::Result<Bytes>>) -> vfs::ByteStream {
    Box::pin(futures::stream::iter(parts))
}

fn body(b: &'static [u8]) -> vfs::ByteStream {
    bytes(vec![Ok(Bytes::from_static(b))])
}

async fn read(t: &TestApp, m: &Mount, rel: &str, start: u64, end: u64) -> std::io::Result<Vec<u8>> {
    let node = vfs::stat(&t.st, m, rel).await.unwrap();
    read_node(t, m, rel, &node, start, end).await
}

async fn read_node(
    t: &TestApp,
    m: &Mount,
    rel: &str,
    node: &vfs::Node,
    start: u64,
    end: u64,
) -> std::io::Result<Vec<u8>> {
    let mut s = vfs::read_stream(&t.st, m, rel, node, start, end)
        .await
        .unwrap();
    let mut out = Vec::new();
    while let Some(b) = s.next().await {
        out.extend_from_slice(&b?);
    }
    Ok(out)
}

/// A save over `rel` as it is now, based on `base`.
async fn save_over(t: &TestApp, m: &Mount, rel: &str, base: &[u8]) -> Expect {
    Expect::Etag {
        etag: vfs::etag_for(&vfs::stat(&t.st, m, rel).await.unwrap()),
        base: Some(Hash::of(base)),
    }
}

// ------------------------------------------------------------- listing

#[tokio::test]
async fn the_volume_root_has_no_row() {
    let Some(t) = app().await else { return };
    let (m, _) = disk(&t).await;
    assert_eq!(vfs::node_id(&t.st, m.volume_id, "").await.unwrap(), None);
}

#[tokio::test]
async fn a_fresh_listing_is_not_scanned_again() {
    let Some(t) = app_with(|c| c.raw_ttl_secs = 3600).await else {
        return;
    };
    let (_, disk) = disk(&t).await;
    std::fs::write(disk.join("a"), "a").unwrap();
    assert_eq!(t.names("D").await, ["a"]);
    std::fs::write(disk.join("b"), "b").unwrap();
    assert_eq!(t.names("D").await, ["a"]);
}

#[tokio::test]
async fn opens_waiting_for_the_same_scan_share_it() {
    let Some(t) = app().await else { return };
    let (m, disk) = disk(&t).await;
    std::fs::write(disk.join("a"), "a").unwrap();
    let lists = Arc::new(AtomicUsize::new(0));
    let n = lists.clone();
    let hook_: Hook = Arc::new(move |what, _| {
        n.fetch_add((what == "list") as usize, Ordering::SeqCst);
        Box::pin(async { Ok(()) })
    });
    hook(
        &t.st,
        m.connection_id,
        Hooked {
            hook: hook_,
            no_times: false,
        },
    )
    .await;
    assert_eq!(t.names("D").await, ["a"]);
    let one = lists.swap(0, Ordering::SeqCst);
    let lock = vfs::lock_volume(&t.st, m.volume_id).await.unwrap();
    let release = async {
        let queue = t.st.volume_locks.get(&m.volume_id).unwrap().clone();
        queued(queue, 2).await;
        lock.release().await.unwrap();
    };
    let (a, b, ()) = tokio::join!(t.names("D"), t.names("D"), release);
    assert_eq!((a, b), (vec!["a".to_string()], vec!["a".to_string()]));
    assert_eq!(lists.load(Ordering::SeqCst), one, "one scan for both");
}

#[tokio::test]
async fn background_rescans_wait_for_a_slot_and_survive_errors() {
    let Some(t) = app_with(|c| c.raw_background_rescan = true).await else {
        return;
    };
    let (m, disk) = disk(&t).await;
    std::fs::write(disk.join("a"), "a").unwrap();
    assert_eq!(t.names("D").await, ["a"]);
    std::fs::write(disk.join("b"), "b").unwrap();
    // No free slot: answered from the cache, and no rescan is started.
    let all =
        t.st.rescan_slots
            .clone()
            .acquire_many_owned(2)
            .await
            .unwrap();
    assert_eq!(t.names("D").await, ["a"]);
    assert!(t.st.rescans.is_empty());
    drop(all);
    // A rescan that fails leaves the cache as it was; a later one works.
    let failed = Arc::new(tokio::sync::Notify::new());
    let f = failed.clone();
    hook(
        &t.st,
        m.connection_id,
        at("list", "/", 1, move || {
            f.notify_one();
            broken()
        }),
    )
    .await;
    assert_eq!(t.names("D").await, ["a"]);
    failed.notified().await;
    for _ in 0..500 {
        if t.names("D").await == ["a", "b"] {
            return;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("never rescanned");
}

#[tokio::test]
async fn a_missing_base_folder_is_made_again_a_missing_folder_is_not() {
    let Some(t) = app().await else { return };
    let (m, disk) = disk(&t).await;
    t.ok(
        "POST",
        "/api/mounts",
        json!({"path": "S", "connection_id": m.connection_id, "base_path": "sub", "mode": "raw"}),
    )
    .await;
    // (Local folders list as empty when missing; other backends say so.)
    let missing = || Err(Error::new(ErrorKind::NotFound, "no such folder"));
    hook(&t.st, m.connection_id, at("list", "sub/", 1, missing)).await;
    assert!(!disk.join("sub").exists());
    assert!(t.names("S").await.is_empty());
    assert!(disk.join("sub").is_dir());

    std::fs::create_dir(disk.join("d")).unwrap();
    assert_eq!(t.names("D").await, ["d", "sub"]);
    hook(&t.st, m.connection_id, at("list", "d/", 1, missing)).await;
    let (s, v) = t.get("/api/files/list?path=D%2Fd").await;
    assert_eq!(s, StatusCode::NOT_FOUND, "{v}");
}

#[tokio::test]
async fn entries_listed_without_times_are_looked_at_one_by_one() {
    let Some(t) = app().await else { return };
    let (m, disk) = disk(&t).await;
    std::fs::create_dir(disk.join("d")).unwrap();
    std::fs::write(disk.join("a"), "four").unwrap();
    std::fs::write(disk.join("b"), "b").unwrap();
    assert_eq!(t.names("D").await, ["d", "a", "b"]);
    std::fs::write(disk.join("a"), "sixsix").unwrap();
    // The second one fails: it is still there, so it stays as it was.
    let mut layer = at("stat", "b", 1, broken);
    layer.no_times = true;
    hook(&t.st, m.connection_id, layer).await;
    assert_eq!(t.names("D").await, ["d", "a", "b"]);
    let a = vfs::get_node(&t.st, m.volume_id, "a")
        .await
        .unwrap()
        .unwrap();
    assert_eq!((a.size, a.is_dir), (6, false));
}

#[tokio::test]
async fn a_folder_that_became_a_file_takes_its_rows_along() {
    let Some(t) = app().await else { return };
    let (m, disk) = disk(&t).await;
    std::fs::create_dir(disk.join("x")).unwrap();
    std::fs::write(disk.join("x/in"), "in").unwrap();
    assert_eq!(t.names("D").await, ["x"]);
    assert_eq!(t.names("D/x").await, ["in"]);
    std::fs::remove_dir_all(disk.join("x")).unwrap();
    std::fs::write(disk.join("x"), "file").unwrap();
    assert_eq!(t.names("D").await, ["x"]);
    assert!(
        !vfs::get_node(&t.st, m.volume_id, "x")
            .await
            .unwrap()
            .unwrap()
            .is_dir
    );
    assert!(
        vfs::get_node(&t.st, m.volume_id, "x/in")
            .await
            .unwrap()
            .is_none()
    );
}

// ------------------------------------------------------------- reading

#[tokio::test]
async fn ranges_without_range_reads() {
    let Some(t) = app().await else { return };
    let (mut m, disk) = disk(&t).await;
    let data = pseudo(100_000, 1);
    std::fs::write(disk.join("f"), &data).unwrap();
    t.upload("h", &data).await;
    let mut root = at_path(&t, "").await;
    (m.range_read, root.range_read) = (false, false);
    for (m, rel) in [(&m, "f"), (&root, "h")] {
        for (a, b) in [
            (0, 100_000),
            (7, 7),
            (0, 10),
            (70_000, 70_001),
            (99_999, 100_000),
        ] {
            let got = read(&t, m, rel, a, b).await.unwrap();
            assert!(got == data[a as usize..b as usize], "{rel} {a}..{b}");
        }
    }
    // An error of the backend reaches the reader, also past a skipped start.
    let node = vfs::stat(&t.st, &m, "f").await.unwrap();
    hook(&t.st, m.connection_id, failing("read", |_| true)).await;
    for start in [0, 5] {
        assert!(read_node(&t, &m, "f", &node, start, 10).await.is_err());
    }
}

#[tokio::test]
async fn a_damaged_chunk_list_is_an_error_not_short_data() {
    let Some(t) = app().await else { return };
    t.upload("h", b"hello").await;
    let m = at_path(&t, "").await;
    let good = vfs::stat(&t.st, &m, "h").await.unwrap();
    for chunks in [vec![], vec![vec![1, 2, 3]]] {
        let mut node = good.clone();
        node.chunks = Some(chunks);
        let e = read_node(&t, &m, "h", &node, 0, 5).await.unwrap_err();
        assert!(e.to_string().contains("chunk"), "{e}");
    }
}

// ------------------------------------------------------------- writing

#[tokio::test]
async fn a_file_is_never_expected_where_a_folder_is() {
    let Some(t) = app().await else { return };
    let (m, disk) = disk(&t).await;
    std::fs::create_dir(disk.join("d")).unwrap();
    let r = vfs::write_stream_if(&t.st, &m, "d", body(b"x"), &Expect::Absent).await;
    assert!(matches!(r, Err(ApiError::Conflict(_))));
    let root = at_path(&t, "").await;
    let r = vfs::put_hashed_file(&t.st, &root, "f", &[], &[1], None).await;
    assert!(matches!(r, Err(ApiError::BadRequest(_))));
}

#[tokio::test]
async fn a_save_is_refused_when_the_file_changed_at_any_step() {
    let Some(t) = app().await else { return };
    let (m, disk) = disk(&t).await;
    let file = disk.join("f");
    let refused =
        |r: std::result::Result<_, ApiError>| matches!(r, Err(ApiError::PreconditionFailed(_)));

    // Too big to have been edited.
    let big = pseudo(vfs::BASE_CHECK_MAX as usize + 1, 2);
    std::fs::write(&file, &big).unwrap();
    let e = save_over(&t, &m, "f", &big).await;
    assert!(refused(
        vfs::write_stream_if(&t.st, &m, "f", body(b"new"), &e).await
    ));

    // Changed between the first look and the one under the lock.
    std::fs::write(&file, "base").unwrap();
    let e = save_over(&t, &m, "f", b"base").await;
    let f = file.clone();
    hook(
        &t.st,
        m.connection_id,
        at("stat", "f", 2, move || {
            std::fs::write(&f, "someone else").unwrap();
            Ok(())
        }),
    )
    .await;
    assert!(refused(
        vfs::write_stream_if(&t.st, &m, "f", body(b"new"), &e).await
    ));
    assert_eq!(std::fs::read(&file).unwrap(), b"someone else");

    // Changed while its content is compared; then an error at each look.
    let e = save_over(&t, &m, "f", b"someone else").await;
    let changed = || Err(Error::new(ErrorKind::ConditionNotMatch, "changed"));
    hook(&t.st, m.connection_id, at("read", "f", 1, changed)).await;
    assert!(refused(
        vfs::write_stream_if(&t.st, &m, "f", body(b"new"), &e).await
    ));
    for what in ["read", "stat"] {
        t.st.ops.clear();
        hook(&t.st, m.connection_id, at(what, "f", 1, broken)).await;
        let r = vfs::write_stream_if(&t.st, &m, "f", body(b"new"), &e).await;
        assert!(matches!(r, Err(ApiError::Internal(_))), "{what}");
    }
    assert_eq!(std::fs::read(&file).unwrap(), b"someone else");
}

#[tokio::test]
async fn a_save_also_locks_a_mount_made_over_the_same_folder_meanwhile() {
    let Some(t) = app().await else { return };
    let (m, disk) = disk(&t).await;
    std::fs::write(disk.join("f"), "base").unwrap();
    // A connection whose place can't be told is passed over.
    let v = t
        .ok(
            "POST",
            "/api/connections",
            json!({"name": "Other", "config": {"kind": "local", "path": "other"}}),
        )
        .await;
    let other = v["id"].as_i64().unwrap();
    t.ok(
        "POST",
        "/api/mounts",
        json!({"path": "O", "connection_id": other, "mode": "raw"}),
    )
    .await;
    sqlx::query("UPDATE connections SET storage_id = NULL, config_enc = 'x' WHERE id = $1")
        .bind(other)
        .execute(&t.st.db)
        .await
        .unwrap();

    let e = save_over(&t, &m, "f", b"base").await;
    let lock = vfs::lock_volume(&t.st, m.volume_id).await.unwrap();
    let add = async {
        // The save waits for the lock, with the old set of volumes.
        let queue = t.st.volume_locks.get(&m.volume_id).unwrap().clone();
        queued(queue, 1).await;
        sqlx::query(
            "INSERT INTO volumes (connection_id, base_path, mode) VALUES ($1, 'sub', 'raw')",
        )
        .bind(m.connection_id)
        .execute(&t.st.db)
        .await
        .unwrap();
        lock.release().await.unwrap();
    };
    let (r, ()) = tokio::join!(vfs::write_stream_if(&t.st, &m, "f", body(b"new"), &e), add);
    r.unwrap();
    assert_eq!(std::fs::read(disk.join("f")).unwrap(), b"new");
}

#[tokio::test]
async fn an_upload_that_fails_at_any_step_leaves_no_file() {
    let Some(t) = app().await else { return };
    let (m, disk) = disk(&t).await;
    std::fs::create_dir(disk.join("d")).unwrap();
    // The sender goes away.
    let gone = Err(std::io::Error::other("connection reset"));
    let r = vfs::write_stream(&t.st, &m, "d/f", bytes(vec![Ok("half".into()), gone])).await;
    assert!(matches!(r, Err(ApiError::Internal(_))));
    // The storage fails before the first byte, or before the file is shown.
    for n in [1, 2] {
        t.st.ops.clear();
        hook(&t.st, m.connection_id, at("stat", "d", n, broken)).await;
        let r = vfs::write_stream(&t.st, &m, "d/f", body(b"all")).await;
        assert!(matches!(r, Err(ApiError::Internal(_))), "look {n}");
    }
    // The database goes away while the bytes come in.
    let db = t.st.db.clone();
    let input = Box::pin(futures::stream::once(async move {
        db.close().await;
        Ok(Bytes::from_static(b"all"))
    }));
    assert!(vfs::write_stream(&t.st, &m, "d/f", input).await.is_err());
    assert_eq!(std::fs::read_dir(disk.join("d")).unwrap().count(), 0);
}

// ----------------------------------------------------- deletes and moves

#[tokio::test]
async fn only_the_expected_version_is_deleted() {
    let Some(t) = app().await else { return };
    let (m, disk) = disk(&t).await;
    std::fs::write(disk.join("f"), "one").unwrap();
    let seen = vfs::stat(&t.st, &m, "f").await.unwrap();
    std::fs::write(disk.join("f"), "changed").unwrap();
    assert!(
        !vfs::delete_if_unchanged(&t.st, &m, "f", &seen)
            .await
            .unwrap()
    );
    let now = vfs::stat(&t.st, &m, "f").await.unwrap();
    assert!(
        vfs::delete_if_unchanged(&t.st, &m, "f", &now)
            .await
            .unwrap()
    );
    assert!(!disk.join("f").exists());
}

#[tokio::test]
async fn a_move_never_lands_on_what_appeared_meanwhile() {
    let Some(t) = app().await else { return };
    let (m, disk) = disk(&t).await;
    std::fs::write(disk.join("a"), "a").unwrap();
    let b = disk.join("b");
    let path = b.clone();
    // The first look finds the name free, the one under the lock doesn't.
    hook(
        &t.st,
        m.connection_id,
        at("stat", "b", 2, move || {
            std::fs::write(&path, "mine").unwrap();
            Ok(())
        }),
    )
    .await;
    let r = vfs::move_path(&t.st, 1, "D/a", "D/b").await;
    assert!(matches!(r, Err(ApiError::Conflict(_))), "{r:?}");
    assert_eq!(std::fs::read(&b).unwrap(), b"mine");
    assert_eq!(std::fs::read(disk.join("a")).unwrap(), b"a");
    // Nor where the storage can't say whether something is there.
    hook(&t.st, m.connection_id, failing("stat", |p| p == "b")).await;
    let moved = vfs::move_path(&t.st, 1, "D/a", "D/b").await;
    let copied = vfs::copy_path(&t.st, 1, "D/a", "D/b").await;
    for r in [moved, copied] {
        assert!(matches!(r, Err(ApiError::Internal(_))), "{r:?}");
    }
    assert_eq!(std::fs::read(&b).unwrap(), b"mine");
}

#[tokio::test]
async fn a_copy_that_reads_back_wrong_is_removed_and_the_source_kept() {
    let Some(t) = app().await else { return };
    let (m, disk) = disk(&t).await;
    t.upload("src", b"right").await;
    let dst = disk.join("dst");
    let path = dst.clone();
    hook(
        &t.st,
        m.connection_id,
        at("read", "dst", 1, move || {
            std::fs::write(&path, "wrong").unwrap();
            Ok(())
        }),
    )
    .await;
    let r = vfs::move_path(&t.st, 1, "src", "D/dst").await;
    assert!(matches!(r, Err(ApiError::Internal(_))), "{r:?}");
    assert!(!dst.exists());
    assert_eq!(t.download("src").await, b"right");
}
