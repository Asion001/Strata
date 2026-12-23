//! Hashed store against a local folder, and against S3 (MinIO) when
//! `STRATA_TEST_S3_ENDPOINT` is set (see docs/DEVELOPMENT.md).
use bytes::Bytes;
use strata_storage::{ConnectionConfig, Hash, HashedStore};

async fn exercise(store: HashedStore) {
    let data = Bytes::from_static(b"hello strata");
    let h = Hash::of(&data);
    assert!(!store.exists(&h).await.unwrap());
    store.put(&h, data.clone()).await.unwrap();
    store.put(&h, data.clone()).await.unwrap(); // idempotent
    assert!(store.exists(&h).await.unwrap());
    assert_eq!(store.get(&h).await.unwrap(), data);
    assert_eq!(
        store.get_range(&h, 6..12).await.unwrap(),
        Bytes::from_static(b"strata")
    );
    assert!(store.verify(&h).await.unwrap());
    let x = store.blob_name(&h);
    assert!(
        store
            .blob_path(&h)
            .ends_with(&format!("blobs/{}/{}/{}", &x[..2], &x[2..4], x))
    );
    // wrong hash rejected
    assert!(store.put(&Hash::of(b"other"), data.clone()).await.is_err());
    store.delete(&h).await.unwrap();
    assert!(!store.exists(&h).await.unwrap());
}

#[tokio::test]
async fn local_hashed_store() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = ConnectionConfig::Local {
        path: "conn".into(),
    };
    cfg.create_local_root(dir.path()).unwrap();
    let op = cfg.operator(dir.path()).unwrap();
    exercise(HashedStore::new(op, "store")).await;
}

#[tokio::test]
async fn s3_hashed_store() {
    let Ok(endpoint) = std::env::var("STRATA_TEST_S3_ENDPOINT") else {
        eprintln!("skipping: STRATA_TEST_S3_ENDPOINT not set");
        return;
    };
    let cfg = ConnectionConfig::S3 {
        bucket: std::env::var("STRATA_TEST_S3_BUCKET").unwrap_or_else(|_| "strata-test".into()),
        region: None,
        endpoint: Some(endpoint),
        access_key_id: std::env::var("STRATA_TEST_S3_KEY").unwrap_or_else(|_| "minioadmin".into()),
        secret_access_key: std::env::var("STRATA_TEST_S3_SECRET")
            .unwrap_or_else(|_| "minioadmin".into()),
        root: Some(format!("/t{}", rand::random::<u32>())),
    };
    let op = cfg.operator(std::path::Path::new("/nonexistent")).unwrap();
    exercise(HashedStore::new(op, "")).await;
}

#[tokio::test]
async fn keyed_names_hide_content_hashes() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = ConnectionConfig::Local { path: "k".into() };
    cfg.create_local_root(dir.path()).unwrap();
    let op = cfg.operator(dir.path()).unwrap();
    let plain = HashedStore::new(op.clone(), "s");
    let keyed = HashedStore::new(op, "s").with_naming_key([7u8; 32]);
    let h = Hash::of(b"x");
    assert_ne!(plain.blob_path(&h), keyed.blob_path(&h));
    assert!(!keyed.blob_path(&h).contains(&h.hex()));
    exercise(keyed).await;
}

fn local(dir: &std::path::Path, name: &str) -> HashedStore {
    let cfg = ConnectionConfig::Local { path: name.into() };
    cfg.create_local_root(dir).unwrap();
    HashedStore::new(cfg.operator(dir).unwrap(), "store")
}

/// Every file below `p`, as paths relative to it.
fn files(p: &std::path::Path) -> Vec<String> {
    fn walk(base: &std::path::Path, p: &std::path::Path, out: &mut Vec<String>) {
        for e in std::fs::read_dir(p).into_iter().flatten().flatten() {
            if e.path().is_dir() {
                walk(base, &e.path(), out);
            } else {
                out.push(e.path().strip_prefix(base).unwrap().display().to_string());
            }
        }
    }
    let mut out = Vec::new();
    walk(p, p, &mut out);
    out.sort();
    out
}

#[test]
fn debug_output_never_shows_the_naming_key() {
    let dir = tempfile::tempdir().unwrap();
    let keyed = local(dir.path(), "d").with_naming_key([0xab; 32]);
    let shown = format!("{keyed:?}");
    assert!(shown.contains("keyed: true"), "{shown}");
    assert!(
        !shown.to_lowercase().contains("abab"),
        "the key leaked: {shown}"
    );
    let h = Hash::of(b"x");
    assert_eq!(format!("{h:?}"), format!("Hash({})", h.hex()));
}

#[tokio::test]
async fn overwrite_refuses_bytes_that_are_not_the_blob() {
    let dir = tempfile::tempdir().unwrap();
    let store = local(dir.path(), "m");
    let h = Hash::of(b"right");
    assert!(
        store
            .put_overwrite(&h, Bytes::from_static(b"wrong"))
            .await
            .is_err()
    );
    assert!(!store.exists(&h).await.unwrap());
    assert!(
        files(&dir.path().join("m")).is_empty(),
        "nothing may be written"
    );
}

#[tokio::test]
async fn overwrite_repairs_a_damaged_object() {
    let dir = tempfile::tempdir().unwrap();
    let store = local(dir.path(), "r");
    let data = Bytes::from_static(b"the real bytes");
    let h = Hash::of(&data);
    store.put(&h, data.clone()).await.unwrap();
    // A crashed GC or a disk error left something else under its name.
    let on_disk = dir.path().join("r").join(store.blob_path(&h));
    std::fs::write(&on_disk, b"garbage").unwrap();
    assert!(!store.verify(&h).await.unwrap());
    // put() trusts what exists; put_overwrite() writes it again.
    store.put(&h, data.clone()).await.unwrap();
    assert!(!store.verify(&h).await.unwrap());
    store.put_overwrite(&h, data.clone()).await.unwrap();
    assert_eq!(store.get(&h).await.unwrap(), data);
    // No temporary object is left behind.
    assert_eq!(files(&dir.path().join("r")), vec![store.blob_path(&h)]);
}

#[tokio::test]
async fn a_failed_rename_leaves_no_temporary_object() {
    let dir = tempfile::tempdir().unwrap();
    let store = local(dir.path(), "f");
    let data = Bytes::from_static(b"blocked");
    let h = Hash::of(&data);
    // Something that can't be replaced by a file sits where the blob goes.
    let target = dir.path().join("f").join(store.blob_path(&h));
    std::fs::create_dir_all(target.join("inside")).unwrap();
    assert!(store.put_overwrite(&h, data).await.is_err());
    let left: Vec<String> = files(&dir.path().join("f"))
        .into_iter()
        .filter(|f| f.contains("/tmp/") || f.starts_with("store/tmp"))
        .collect();
    assert!(left.is_empty(), "temporary objects left: {left:?}");
}

#[cfg(unix)]
#[tokio::test]
async fn a_failing_stat_is_an_error_not_a_missing_blob() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let store = local(dir.path(), "p");
    let data = Bytes::from_static(b"present");
    let h = Hash::of(&data);
    store.put(&h, data).await.unwrap();
    let blobs = dir.path().join("p/store/blobs");
    std::fs::set_permissions(&blobs, std::fs::Permissions::from_mode(0o000)).unwrap();
    if std::fs::read_dir(&blobs).is_ok() {
        // (Running as root: permissions don't apply.)
        std::fs::set_permissions(&blobs, std::fs::Permissions::from_mode(0o755)).unwrap();
        return;
    }
    // "Can't tell" must never read as "not there" (a caller would write
    // the blob again, or GC would think it gone).
    let r = store.exists(&h).await;
    std::fs::set_permissions(&blobs, std::fs::Permissions::from_mode(0o755)).unwrap();
    assert!(r.is_err(), "got {r:?}");
    assert!(store.exists(&h).await.unwrap());
}

#[test]
fn hashes_as_text_and_bytes() {
    let h = Hash::of(b"");
    let hex = "af1349b9f5f9a1a6a0404dea36dcc9499bcb25c9adc112b7cc9a93cae41f3262";
    assert_eq!(h.hex(), hex);
    assert_eq!(h.to_string(), hex);
    assert_eq!(hex.parse::<Hash>().unwrap(), h);
    assert_eq!(Hash::from_slice(&h.0), Some(h));
    assert_eq!(Hash::from_slice(&h.0[1..]), None);
}
