//! Versions the storage keeps itself, on raw mounts (task 061): snapshot
//! folders of a local connection (plain `.snapshots/<name>`, snapper's
//! `.snapshots/<n>/snapshot` with `info.xml`, ZFS's `.zfs/snapshot/<name>`)
//! and S3 object versions (MinIO, needs Docker). Listed, served and restored
//! from, never removed.

mod common;

use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use axum::body::Body;
use axum::http::StatusCode;
use common::*;
use serde_json::{Value, json};

/// Write `bytes` at `path` with this mtime (seconds after the epoch).
fn put(path: &Path, bytes: &[u8], mtime: u64) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, bytes).unwrap();
    set_mtime(path, mtime);
}

fn set_mtime(path: &Path, secs: u64) {
    let t = SystemTime::UNIX_EPOCH + Duration::from_secs(secs);
    std::fs::File::open(path).unwrap().set_modified(t).unwrap();
}

/// The id of snapshot `name` in the snapshot folder `set`.
fn sid(set: &Path, name: &str) -> String {
    let key = blake3::hash(set.canonicalize().unwrap().as_os_str().as_encoded_bytes()).to_hex();
    format!("snap:{}:{name}", &key[..12])
}

fn date(v: &Value) -> chrono::DateTime<chrono::FixedOffset> {
    chrono::DateTime::parse_from_rfc3339(v.as_str().unwrap()).unwrap()
}

/// A local connection `name` mounted raw at `at` (its folder inside it:
/// `base`). Returns the connection's folder.
async fn raw_mount(t: &TestApp, name: &str, at: &str, base: &str) -> PathBuf {
    let dir = t.dir.path().join("local").join(name);
    std::fs::create_dir_all(&dir).unwrap();
    let c = t
        .ok(
            "POST",
            "/api/connections",
            json!({"name": name, "config": {"kind": "local", "path": name}}),
        )
        .await;
    t.ok(
        "POST",
        "/api/mounts",
        json!({"path": at, "connection_id": c["id"], "base_path": base, "mode": "raw"}),
    )
    .await;
    dir
}

async fn versions(t: &TestApp, path: &str) -> Value {
    let (s, v) = t
        .get(&format!("/api/files/versions?path={}", enc(path)))
        .await;
    assert_eq!(s, StatusCode::OK, "{v}");
    v
}

async fn bytes_of(t: &TestApp, path: &str, id: &str, range: Option<&str>) -> (StatusCode, Vec<u8>) {
    let extra: Vec<(&str, &str)> = range.map(|r| ("range", r)).into_iter().collect();
    let (s, b, _) = t
        .raw(
            "GET",
            &format!("/api/files/versions/{}/content?path={}", enc(id), enc(path)),
            Body::empty(),
            &extra,
        )
        .await;
    (s, b)
}

async fn call(
    t: &TestApp,
    method: &str,
    path: &str,
    id: &str,
    if_match: Option<&str>,
) -> StatusCode {
    let extra: Vec<(&str, &str)> = if_match.map(|e| ("if-match", e)).into_iter().collect();
    let tail = if method == "POST" { "/restore" } else { "" };
    t.raw(
        method,
        &format!("/api/files/versions/{}{tail}?path={}", enc(id), enc(path)),
        Body::empty(),
        &extra,
    )
    .await
    .0
}

async fn current(t: &TestApp, path: &str) -> Vec<u8> {
    let (s, b, _) = t
        .raw(
            "GET",
            &format!("/api/files/content?path={}", enc(path)),
            Body::empty(),
            &[],
        )
        .await;
    assert_eq!(s, StatusCode::OK);
    b
}

/// `v` without its `etag` (the file's own, checked to be there).
fn no_etag(mut v: Value) -> Value {
    let tag = v.as_object_mut().unwrap().remove("etag").unwrap();
    assert!(tag.as_str().unwrap().starts_with("\"r3-"), "{tag}");
    v
}
#[tokio::test]
async fn snapshot_folders_list_serve_and_restore() {
    let Some(t) = app().await else { return };
    let dir = raw_mount(&t, "snap", "S", "").await;
    put(&dir.join("docs/a.txt"), b"current", 3000);
    let snaps = dir.join(".snapshots");
    let id = |n: &str| sid(&snaps, n);
    put(&snaps.join("day-1/docs/a.txt"), b"first draft", 1000);
    put(&snaps.join("day-2/docs/a.txt"), b"second draft!", 2000);
    // The same size and date as the file now: not an earlier version.
    put(&snaps.join("day-3/docs/a.txt"), b"current", 3000);
    // A snapshot from before the file existed.
    std::fs::create_dir_all(snaps.join("day-0/docs")).unwrap();
    for (i, d) in ["day-0", "day-1", "day-2", "day-3"].iter().enumerate() {
        set_mtime(&snaps.join(d), 10_000 + i as u64 * 100);
    }

    let v = versions(&t, "S/docs/a.txt").await;
    assert_eq!(v["supported"], true);
    assert_eq!(v["keeper"], "snapshot");
    let list = v["versions"].as_array().unwrap();
    let ids: Vec<&str> = list.iter().map(|v| v["id"].as_str().unwrap()).collect();
    assert_eq!(ids, [&*id("day-2"), &*id("day-1")], "{v}");
    assert_eq!(list[0]["source"], "snapshot");
    assert_eq!(list[0]["label"], "day-2");
    assert_eq!(list[0]["size"], 13);
    assert_eq!(list[1]["mtime"], "1970-01-01T00:16:40Z");

    // Served like the file's own content: whole or a range.
    let (s, b) = bytes_of(&t, "S/docs/a.txt", &id("day-1"), None).await;
    assert_eq!((s, b.as_slice()), (StatusCode::OK, &b"first draft"[..]));
    let (s, b) = bytes_of(&t, "S/docs/a.txt", &id("day-1"), Some("bytes=6-10")).await;
    assert_eq!(
        (s, b.as_slice()),
        (StatusCode::PARTIAL_CONTENT, &b"draft"[..])
    );
    // Only snapshots that hold the file; not names that aren't snapshots
    // of it, nor other folders' ids.
    for id in [
        &*id("day-0"),
        &*id("nope"),
        &*id(".."),
        &*id("../x"),
        &*id("day-1/docs"),
        "snap:000000000000:day-1",
        "snap:x:day-1",
        "snap:day-1",
        "s3:abc",
        "x",
    ] {
        assert_eq!(
            bytes_of(&t, "S/docs/a.txt", id, None).await.0,
            StatusCode::NOT_FOUND,
            "{id}"
        );
    }

    // Never removed from here.
    assert_eq!(
        call(&t, "DELETE", "S/docs/a.txt", &id("day-1"), None).await,
        StatusCode::BAD_REQUEST
    );
    assert!(snaps.join("day-1/docs/a.txt").exists());

    // Restore: refused when the file changed since the client looked,
    // then written back like a save.
    assert_eq!(
        call(
            &t,
            "POST",
            "S/docs/a.txt",
            &id("day-1"),
            Some("\"r3-stale\"")
        )
        .await,
        StatusCode::PRECONDITION_FAILED
    );
    assert_eq!(current(&t, "S/docs/a.txt").await, b"current");
    // The file's own ETag isn't enough here: its date is whole seconds, so
    // it could have changed without its ETag changing. With the hash of
    // what it holds, it goes ahead.
    let tag = versions(&t, "S/docs/a.txt").await["etag"]
        .as_str()
        .unwrap()
        .to_string();
    assert_eq!(
        call(&t, "POST", "S/docs/a.txt", &id("day-2"), Some(&tag)).await,
        StatusCode::PRECONDITION_FAILED
    );
    let url = format!(
        "/api/files/versions/{}/restore?path={}",
        enc(&id("day-2")),
        enc("S/docs/a.txt")
    );
    let wrong = blake3::hash(b"something else").to_hex().to_string();
    let base = blake3::hash(b"current").to_hex().to_string();
    for (hash, want) in [
        (wrong.as_str(), StatusCode::PRECONDITION_FAILED),
        ("not a hash", StatusCode::BAD_REQUEST),
        (base.as_str(), StatusCode::OK),
    ] {
        let headers = [("if-match", tag.as_str()), ("x-strata-base-hash", hash)];
        let (s, b, _) = t.raw("POST", &url, Body::empty(), &headers).await;
        assert_eq!(s, want, "{tag} {}", String::from_utf8_lossy(&b));
    }
    assert_eq!(current(&t, "S/docs/a.txt").await, b"second draft!");
    // Without If-Match (or with `*`), as long as the file is there.
    assert_eq!(
        call(&t, "POST", "S/docs/a.txt", &id("day-1"), Some("*")).await,
        StatusCode::OK
    );
    assert_eq!(
        call(&t, "POST", "S/docs/a.txt", &id("day-1"), None).await,
        StatusCode::OK
    );
    assert_eq!(current(&t, "S/docs/a.txt").await, b"first draft");
    assert_eq!(
        std::fs::read(snaps.join("day-1/docs/a.txt")).unwrap(),
        b"first draft"
    );
    // The snapshot that matched the old content is an earlier version now.
    let v = versions(&t, "S/docs/a.txt").await;
    let ids: Vec<&str> = v["versions"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v["id"].as_str().unwrap())
        .collect();
    assert_eq!(ids, [&*id("day-3"), &*id("day-2"), &*id("day-1")], "{v}");
}

#[tokio::test]
async fn snapper_and_zfs_layouts_and_mounts_of_a_subfolder() {
    let Some(t) = app().await else { return };
    // Mounted from a subfolder: the snapshots are of the connection's
    // folder, above the mount.
    let dir = raw_mount(&t, "vol", "V", "photos").await;
    put(&dir.join("photos/p.jpg"), b"now", 5000);
    let snapper = dir.join(".snapshots/12");
    put(&snapper.join("snapshot/photos/p.jpg"), b"then", 4000);
    std::fs::write(
        snapper.join("info.xml"),
        "<?xml version=\"1.0\"?>\n<snapshot>\n  <type>single</type>\n  <num>12</num>\n  <date>2026-11-30 22:15:00</date>\n</snapshot>\n",
    )
    .unwrap();
    put(
        &dir.join(".zfs/snapshot/auto-hourly/photos/p.jpg"),
        b"earlier",
        3000,
    );
    // A snapshot's date is the later of its folder's creation time and
    // date (here its date, set ahead of now).
    set_mtime(&dir.join(".zfs/snapshot/auto-hourly"), 4_000_000_000);

    let zfs = |n: &str| sid(&dir.join(".zfs/snapshot"), n);
    let snapper = |n: &str| sid(&dir.join(".snapshots"), n);
    let v = versions(&t, "V/p.jpg").await;
    let list = v["versions"].as_array().unwrap();
    assert_eq!(list.len(), 2, "{v}");
    let ids: Vec<&str> = list.iter().map(|v| v["id"].as_str().unwrap()).collect();
    assert!(ids.contains(&&*snapper("12")), "{v}");
    assert!(ids.contains(&&*zfs("auto-hourly")), "{v}");
    // snapper's own date for when it was taken.
    let twelve = list.iter().find(|v| v["label"] == "12").unwrap();
    assert_eq!(twelve["created_at"], "2026-11-30T22:15:00Z");
    let hourly = list.iter().find(|v| v["label"] == "auto-hourly").unwrap();
    assert_eq!(date(&hourly["created_at"]).timestamp(), 4_000_000_000);
    assert_eq!(
        bytes_of(&t, "V/p.jpg", &snapper("12"), None).await.1,
        b"then"
    );
    assert_eq!(
        bytes_of(&t, "V/p.jpg", &zfs("auto-hourly"), None).await.1,
        b"earlier"
    );
}

#[tokio::test]
async fn links_out_of_a_snapshot_and_folders_are_not_versions() {
    let Some(t) = app().await else { return };
    let dir = raw_mount(&t, "evil", "E", "").await;
    put(&dir.join("a.txt"), b"mine", 2000);
    // Something outside the snapshot (here: outside the connection too).
    let secret = t.dir.path().join("secret.txt");
    put(&secret, b"not yours", 1000);
    std::fs::create_dir_all(dir.join(".snapshots/s1")).unwrap();
    std::os::unix::fs::symlink(&secret, dir.join(".snapshots/s1/a.txt")).unwrap();
    // A folder where the file was.
    std::fs::create_dir_all(dir.join(".snapshots/s2/a.txt")).unwrap();
    // A link inside the snapshot to a file inside it is fine.
    put(&dir.join(".snapshots/s3/real.txt"), b"inside", 1500);
    std::os::unix::fs::symlink("real.txt", dir.join(".snapshots/s3/a.txt")).unwrap();

    let id = |n: &str| sid(&dir.join(".snapshots"), n);
    let v = versions(&t, "E/a.txt").await;
    let ids: Vec<&str> = v["versions"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v["id"].as_str().unwrap())
        .collect();
    assert_eq!(ids, [&*id("s3")], "{v}");
    for id in [&*id("s1"), &*id("s2")] {
        assert_eq!(
            bytes_of(&t, "E/a.txt", id, None).await.0,
            StatusCode::NOT_FOUND
        );
    }
    // Folders have no versions; a plain folder without snapshots keeps none.
    let (s, _) = t.get("/api/files/versions?path=E/.snapshots").await;
    assert_eq!(s, StatusCode::BAD_REQUEST);
    let plain = raw_mount(&t, "plain", "P", "").await;
    put(&plain.join("x.txt"), b"x", 1000);
    assert_eq!(
        no_etag(versions(&t, "P/x.txt").await),
        json!({"versions": [], "supported": false, "keeper": null})
    );
}

/// S3 object versions, against MinIO.
#[tokio::test]
async fn s3_object_versions() {
    use testcontainers_modules::minio::MinIO;
    use testcontainers_modules::testcontainers::ImageExt;
    use testcontainers_modules::testcontainers::core::{ExecCommand, IntoContainerPort};
    use testcontainers_modules::testcontainers::runners::AsyncRunner;

    let Some(t) = app().await else { return };
    // (The image exposes no port itself: map one, as health_minio does.)
    let port = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let minio = match MinIO::default()
        .with_name("cgr.dev/chainguard/minio")
        .with_tag("latest@sha256:304e0bbeb70a9aa0c40ff26d5a9c0a24296019c6d326ba8b75214fb73441d6e9")
        .with_mapped_port(port, 9000.tcp())
        .start()
        .await
    {
        Ok(c) => c,
        Err(e) if std::env::var_os("CI").is_some() => panic!("can't start MinIO: {e:?}"),
        Err(e) => {
            eprintln!("skipping: can't start MinIO (Docker running?): {e}");
            return;
        }
    };
    for cmd in [
        "mc alias set l http://127.0.0.1:9000 minioadmin minioadmin",
        "mc mb l/plain l/versioned",
        "mc version enable l/versioned",
    ] {
        // (Read its output: that waits for it to finish.)
        let mut r = minio
            .exec(ExecCommand::new(["sh", "-c", cmd]))
            .await
            .unwrap();
        r.stdout_to_vec().await.unwrap();
    }
    for (name, bucket) in [("plain", "plain"), ("versioned", "versioned")] {
        let c = t
            .ok(
                "POST",
                "/api/connections",
                json!({"name": name, "config": {
                    "kind": "s3", "bucket": bucket, "region": "us-east-1",
                    "endpoint": format!("http://127.0.0.1:{port}"),
                    "access_key_id": "minioadmin", "secret_access_key": "minioadmin",
                }}),
            )
            .await;
        t.ok(
            "POST",
            "/api/mounts",
            json!({"path": name, "connection_id": c["id"], "base_path": "d", "mode": "raw"}),
        )
        .await;
    }
    for (i, content) in [&b"one"[..], b"two", b"three"].into_iter().enumerate() {
        let mode = if i == 0 { "fail" } else { "replace" };
        t.upload_as("versioned/f.txt", content, mode).await;
        t.upload_as("plain/f.txt", content, mode).await;
    }
    // (A neighbour sharing the prefix isn't a version of it.)
    t.upload("versioned/f.txt.bak", b"other").await;

    assert_eq!(
        no_etag(versions(&t, "plain/f.txt").await),
        json!({"versions": [], "supported": false, "keeper": null})
    );
    let v = versions(&t, "versioned/f.txt").await;
    assert_eq!(v["keeper"], "s3");
    let list = v["versions"].as_array().unwrap();
    assert_eq!(list.len(), 2, "{v}");
    assert!(
        list.iter()
            .all(|v| v["source"] == "s3" && v["id"].as_str().unwrap().starts_with("s3:"))
    );
    let newest = list[0]["id"].as_str().unwrap().to_string();
    let oldest = list[1]["id"].as_str().unwrap().to_string();
    assert_eq!(
        bytes_of(&t, "versioned/f.txt", &newest, None).await.1,
        b"two"
    );
    assert_eq!(
        bytes_of(&t, "versioned/f.txt", &oldest, Some("bytes=1-"))
            .await
            .1,
        b"ne"
    );
    assert_eq!(
        call(&t, "DELETE", "versioned/f.txt", &oldest, None).await,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        call(&t, "POST", "versioned/f.txt", &oldest, None).await,
        StatusCode::OK
    );
    assert_eq!(current(&t, "versioned/f.txt").await, b"one");
    // The bucket kept what the restore replaced; the copy of "one" it
    // restored from looks like the file now, so it isn't listed.
    let v = versions(&t, "versioned/f.txt").await;
    let list = v["versions"].as_array().unwrap();
    assert_eq!(list.len(), 2, "{v}");
    let id = list[0]["id"].as_str().unwrap().to_string();
    assert_eq!(bytes_of(&t, "versioned/f.txt", &id, None).await.1, b"three");
    // Each says when it was replaced: by the next newer one.
    // (S3 dates are whole seconds: these uploads can share one.)
    for v in list {
        assert!(date(&v["created_at"]) >= date(&v["mtime"]), "{v}");
    }
    // The object now isn't one of its earlier versions.
    let mut r = minio
        .exec(ExecCommand::new([
            "sh",
            "-c",
            "mc stat --json l/versioned/d/f.txt",
        ]))
        .await
        .unwrap();
    // (One JSON document per line.)
    let out = String::from_utf8(r.stdout_to_vec().await.unwrap()).unwrap();
    let stat: Value = out
        .lines()
        .filter_map(|l| serde_json::from_str::<Value>(l).ok())
        .find(|v| v["versionID"].is_string())
        .unwrap_or_else(|| panic!("no version id in {out}"));
    let now = stat["versionID"].as_str().unwrap();
    assert_eq!(
        bytes_of(&t, "versioned/f.txt", &format!("s3:{now}"), None)
            .await
            .0,
        StatusCode::NOT_FOUND,
        "{stat}"
    );
    // Not a version of this key, nor one at all.
    // On a bucket without versioning, `null` is the object itself.
    assert_eq!(
        bytes_of(&t, "plain/f.txt", "s3:null", None).await.0,
        StatusCode::NOT_FOUND
    );
    for id in [
        "s3:null",
        "s3:no such version",
        "s3:",
        "snap:000000000000:x",
    ] {
        assert_eq!(
            bytes_of(&t, "versioned/f.txt", id, None).await.0,
            StatusCode::NOT_FOUND,
            "{id}"
        );
    }
}

#[tokio::test]
async fn snapshots_above_a_mount_show_only_its_own_folder() {
    let Some(t) = app().await else { return };
    // The connection's folder is snapshotted as a whole; this mount sees
    // only `alice`.
    let dir = raw_mount(&t, "shared", "A", "alice").await;
    put(&dir.join("alice/f.txt"), b"alice now", 3000);
    put(&dir.join("alice/g.txt"), b"g now", 3000);
    put(&dir.join(".snapshots/s1/bob/x.txt"), b"bob's", 1000);
    put(&dir.join(".snapshots/s1/alice/g.txt"), b"g then", 1000);
    std::fs::create_dir_all(dir.join(".snapshots/s1/alice")).unwrap();
    // Links inside the snapshot, but out of alice's part of it.
    std::os::unix::fs::symlink("../bob/x.txt", dir.join(".snapshots/s1/alice/f.txt")).unwrap();
    // A snapshot whose copy of alice's folder is itself a link out of it.
    std::fs::create_dir_all(dir.join(".snapshots/s2")).unwrap();
    std::os::unix::fs::symlink("bob", dir.join(".snapshots/s2/alice")).unwrap();
    put(&dir.join(".snapshots/s2/bob/g.txt"), b"bob's g", 1000);
    // A snapshot of a folder that has a `snapshot` folder of its own is read
    // as it is, not as snapper's layout: in `.snapshots` without an
    // `info.xml`, in `.zfs` even with one.
    put(&dir.join(".snapshots/s4/alice/g.txt"), b"g in s4", 900);
    put(
        &dir.join(".snapshots/s4/snapshot/alice/g.txt"),
        b"someone's",
        800,
    );
    put(&dir.join(".zfs/snapshot/z1/alice/g.txt"), b"g in z1", 700);
    put(
        &dir.join(".zfs/snapshot/z1/snapshot/alice/g.txt"),
        b"someone's",
        600,
    );
    put(
        &dir.join(".zfs/snapshot/z1/info.xml"),
        b"<date>2026-01-01 00:00:00</date>",
        600,
    );
    // A snapshot that is a link to another folder.
    std::os::unix::fs::symlink(dir.join(".snapshots/s1"), dir.join(".snapshots/s3")).unwrap();

    let id = |n: &str| sid(&dir.join(".snapshots"), n);
    let v = versions(&t, "A/f.txt").await;
    assert_eq!(v["versions"], json!([]), "{v}");
    assert_eq!(
        bytes_of(&t, "A/f.txt", &id("s1"), None).await.0,
        StatusCode::NOT_FOUND
    );
    let v = versions(&t, "A/g.txt").await;
    let ids: Vec<&str> = v["versions"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v["id"].as_str().unwrap())
        .collect();
    let zfs = |n: &str| sid(&dir.join(".zfs/snapshot"), n);
    let mut ids = ids;
    ids.sort();
    let mut want = [id("s1"), id("s4"), zfs("z1")];
    want.sort();
    assert_eq!(ids, want, "{v}");
    assert_eq!(bytes_of(&t, "A/g.txt", &id("s4"), None).await.1, b"g in s4");
    assert_eq!(
        bytes_of(&t, "A/g.txt", &zfs("z1"), None).await.1,
        b"g in z1"
    );
    for id in [&*id("s2"), &*id("s3")] {
        assert_eq!(
            bytes_of(&t, "A/g.txt", id, None).await.0,
            StatusCode::NOT_FOUND,
            "{id}"
        );
    }
}

#[tokio::test]
async fn a_copy_that_changes_after_listing_is_not_served() {
    let Some(t) = app().await else { return };
    let dir = raw_mount(&t, "moving", "M", "").await;
    put(&dir.join("a.txt"), b"now", 3000);
    let copy = dir.join(".snapshots/s1/a.txt");
    put(&copy, b"then, longer", 1000);
    let secret = t.dir.path().join("secret.txt");
    put(&secret, b"secret stuff", 1000);
    let id = |n: &str| sid(&dir.join(".snapshots"), n);
    let v = versions(&t, "M/a.txt").await;
    assert_eq!(v["versions"].as_array().unwrap().len(), 1, "{v}");

    // Shrunk in place: the size it was listed with is gone.
    let f = std::fs::OpenOptions::new().write(true).open(&copy).unwrap();
    f.set_len(4).unwrap();
    drop(f);
    let (s, _) = bytes_of(&t, "M/a.txt", &id("s1"), None).await;
    assert_eq!(s, StatusCode::OK, "a fresh lookup sees the new size");
    assert_eq!(bytes_of(&t, "M/a.txt", &id("s1"), None).await.1, b"then");
    // Swapped for a link out: never followed.
    std::fs::remove_file(&copy).unwrap();
    std::os::unix::fs::symlink(&secret, &copy).unwrap();
    assert_eq!(
        bytes_of(&t, "M/a.txt", &id("s1"), None).await.0,
        StatusCode::NOT_FOUND
    );
}
