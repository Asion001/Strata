//! Previews through the API: RAW files, tiers, cache headers, access.

mod common;

use axum::body::Body;
use axum::http::StatusCode;
use common::*;
use serde_json::json;

fn jpeg(w: u32, h: u32) -> Vec<u8> {
    let img = image::RgbImage::from_fn(w, h, |x, y| image::Rgb([x as u8, y as u8, 60]));
    let mut out = Vec::new();
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, 85)
        .encode_image(&img)
        .unwrap();
    out
}

/// A CR2-like file: a little-endian TIFF whose IFD0 strip is a full-size
/// JPEG, with orientation 6 (rotate 90° clockwise) in IFD0.
fn cr2(w: u32, h: u32) -> Vec<u8> {
    let j = jpeg(w, h);
    let mut b = b"II*\0".to_vec();
    b.extend(8u32.to_le_bytes());
    let entries: [(u16, u16, u32, u32); 3] = [
        (0x0111, 4, 1, 0), // patched below
        (0x0112, 3, 1, 6),
        (0x0117, 4, 1, j.len() as u32),
    ];
    let data_at = 8 + 2 + entries.len() as u32 * 12 + 4;
    b.extend((entries.len() as u16).to_le_bytes());
    for (i, (tag, typ, cnt, val)) in entries.into_iter().enumerate() {
        let val = if i == 0 { data_at } else { val };
        b.extend(tag.to_le_bytes());
        b.extend(typ.to_le_bytes());
        b.extend(cnt.to_le_bytes());
        b.extend(val.to_le_bytes());
    }
    b.extend(0u32.to_le_bytes());
    b.extend(j);
    b
}

fn dims(b: &[u8]) -> (u32, u32) {
    let i = image::load_from_memory(b).unwrap();
    (i.width(), i.height())
}

#[tokio::test]
async fn raw_files_get_oriented_previews_in_both_tiers() {
    let Some(t) = app().await else { return };
    t.upload("shoot/IMG_1.CR2", &cr2(1200, 800)).await;
    let (s, b, h) = t
        .raw(
            "GET",
            "/api/files/thumb?path=shoot/IMG_1.CR2&tier=s",
            Body::empty(),
            &[],
        )
        .await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(h["content-type"], "image/webp");
    assert_eq!(dims(&b), (320, 480), "short edge 320, turned upright");
    let (s, b, _) = t
        .raw(
            "GET",
            "/api/files/thumb?path=shoot/IMG_1.CR2&tier=m",
            Body::empty(),
            &[],
        )
        .await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(dims(&b), (800, 1200), "never upscaled");
    // the older size parameter still works
    let (s, b, _) = t
        .raw(
            "GET",
            "/api/files/thumb?path=shoot/IMG_1.CR2&size=1024",
            Body::empty(),
            &[],
        )
        .await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(dims(&b), (800, 1200));
    let (s, _, _) = t
        .raw(
            "GET",
            "/api/files/thumb?path=shoot/IMG_1.CR2&tier=xl",
            Body::empty(),
            &[],
        )
        .await;
    assert_eq!(s, StatusCode::BAD_REQUEST);
    // a RAW file without a preview, and a file that isn't an image
    t.upload("shoot/broken.nef", b"II*\0\x08\0\0\0\0\0").await;
    t.upload("notes.txt", b"hello").await;
    for p in ["shoot/broken.nef", "notes.txt"] {
        let (s, _, _) = t
            .raw(
                "GET",
                &format!("/api/files/thumb?path={}", enc(p)),
                Body::empty(),
                &[],
            )
            .await;
        assert_eq!(s, StatusCode::BAD_REQUEST, "{p}");
    }
    // remembered: the broken file isn't read again
    let nones = std::fs::read_dir(t.st.cfg.data_dir.join("previews"))
        .unwrap()
        .flatten()
        .flat_map(|d| std::fs::read_dir(d.path()).unwrap().flatten())
        .filter(|f| f.path().extension().is_some_and(|e| e == "none"))
        .count();
    assert_eq!(nones, 1);
    let (s, _, _) = t
        .raw(
            "GET",
            "/api/files/thumb?path=shoot/broken.nef",
            Body::empty(),
            &[],
        )
        .await;
    assert_eq!(s, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn previews_are_immutable_only_for_the_current_version() {
    let Some(t) = app().await else { return };
    t.upload("a.jpg", &jpeg(64, 48)).await;
    let (_, list) = t.get("/api/files/list?path=").await;
    let etag = list["entries"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["name"] == "a.jpg")
        .unwrap()["etag"]
        .as_str()
        .unwrap()
        .to_string();
    let uri = format!("/api/files/thumb?path=a.jpg&tier=s&v={}", enc(&etag));
    let (s, _, h) = t.raw("GET", &uri, Body::empty(), &[]).await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(h["cache-control"], "private, max-age=31536000, immutable");
    let tag = h["etag"].to_str().unwrap().to_string();
    let (s, _, h) = t
        .raw("GET", &uri, Body::empty(), &[("if-none-match", &tag)])
        .await;
    assert_eq!(s, StatusCode::NOT_MODIFIED);
    assert_eq!(h["cache-control"], "private, max-age=31536000, immutable");
    // an old or missing version: revalidate every time
    for uri in [
        "/api/files/thumb?path=a.jpg&v=old",
        "/api/files/thumb?path=a.jpg",
    ] {
        let (s, _, h) = t.raw("GET", uri, Body::empty(), &[]).await;
        assert_eq!(s, StatusCode::OK);
        assert_eq!(h["cache-control"], "private, no-cache", "{uri}");
    }
    // a changed file gets a different preview
    t.upload_replacing("a.jpg", &jpeg(100, 50)).await;
    let (_, b, h2) = t
        .raw(
            "GET",
            "/api/files/thumb?path=a.jpg&tier=m",
            Body::empty(),
            &[],
        )
        .await;
    assert_ne!(h2["etag"].to_str().unwrap(), tag);
    assert_eq!(dims(&b), (100, 50));
}

#[tokio::test]
async fn moved_files_keep_their_previews_and_uploads_warm_them() {
    let Some(t) = app().await else { return };
    t.upload("p/IMG_2.cr2", &cr2(900, 600)).await;
    let count = |t: &TestApp| walkdir(&t.st.cfg.data_dir.join("previews"), "webp");
    // the upload made the S preview in the background
    for _ in 0..100 {
        if count(&t) >= 1 {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    assert_eq!(count(&t), 1, "warmed after upload");
    // with its placeholder beside it
    let dir = t.st.cfg.data_dir.join("previews");
    assert_eq!(walkdir(&dir, "th"), 1);
    t.ok(
        "POST",
        "/api/files/move",
        json!({"from": "p/IMG_2.cr2", "to": "q.cr2"}),
    )
    .await;
    let (s, _, _) = t
        .raw(
            "GET",
            "/api/files/thumb?path=q.cr2&tier=s",
            Body::empty(),
            &[],
        )
        .await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(count(&t), 1, "same content, same cached preview");
}

/// How many files with extension `ext` are under `d`.
fn walkdir(d: &std::path::Path, ext: &str) -> usize {
    std::fs::read_dir(d)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| {
            let p = e.path();
            if p.is_dir() {
                walkdir(&p, ext)
            } else {
                usize::from(p.extension().is_some_and(|x| x == ext))
            }
        })
        .sum()
}

#[tokio::test]
async fn other_users_get_404_and_shares_serve_previews() {
    let Some(mut t) = app().await else { return };
    t.upload("pics/x.raf", &raf()).await;
    let share = t.ok("POST", "/api/shares", json!({"path": "pics"})).await;
    let token = share["token"].as_str().unwrap().to_string();
    let (s, b, h) = t
        .raw(
            "GET",
            &format!("/api/public/{token}/thumb?path=x.raf&tier=m"),
            Body::empty(),
            &[],
        )
        .await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(h["content-type"], "image/webp");
    assert_eq!(dims(&b), (300, 200));
    t.ok(
        "POST",
        "/api/admin/users",
        json!({"username": "bob", "password": "bobpassword"}),
    )
    .await;
    t.login("bob", "bobpassword").await;
    let (s, _, _) = t
        .raw(
            "GET",
            "/api/files/thumb?path=pics/x.raf",
            Body::empty(),
            &[],
        )
        .await;
    assert_eq!(s, StatusCode::NOT_FOUND);
}

fn raf() -> Vec<u8> {
    let j = jpeg(300, 200);
    let mut b = b"FUJIFILMCCD-RAW 0201FF383501".to_vec();
    b.resize(100, 0);
    let off = b.len() as u32;
    b[84..88].copy_from_slice(&off.to_be_bytes());
    b[88..92].copy_from_slice(&(j.len() as u32).to_be_bytes());
    b.extend(j);
    b
}

#[tokio::test]
async fn folders_list_the_placeholders_of_their_images() {
    use base64::Engine;
    let Some(mut t) = app().await else { return };
    t.upload("pics/a.jpg", &jpeg(640, 480)).await;
    t.upload("pics/notes.txt", b"text").await;
    let (s, _, _) = t
        .raw(
            "GET",
            "/api/files/thumb?path=pics/a.jpg&tier=s",
            Body::empty(),
            &[],
        )
        .await;
    assert_eq!(s, StatusCode::OK);
    let uri = "/api/files/placeholders?path=pics";
    let (s, b, h) = t.raw("GET", uri, Body::empty(), &[]).await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(h["cache-control"], "private, no-cache");
    let v: serde_json::Value = serde_json::from_slice(&b).unwrap();
    let hashes = v["hashes"].as_object().unwrap();
    let a = base64::engine::general_purpose::STANDARD
        .decode(hashes["a.jpg"].as_str().unwrap())
        .unwrap();
    assert!(
        (5..=40).contains(&a.len()),
        "a ThumbHash: {} bytes",
        a.len()
    );
    assert!(!hashes.contains_key("notes.txt"));
    // Unchanged: 304.
    let etag = h["etag"].to_str().unwrap().to_string();
    let (s, b, _) = t
        .raw("GET", uri, Body::empty(), &[("if-none-match", &etag)])
        .await;
    assert_eq!(s, StatusCode::NOT_MODIFIED);
    assert!(b.is_empty());
    // Not a folder of this user's.
    let (s, _, _) = t
        .raw(
            "GET",
            "/api/files/placeholders?path=nope",
            Body::empty(),
            &[],
        )
        .await;
    assert_eq!(s, StatusCode::NOT_FOUND);
    t.ok(
        "POST",
        "/api/admin/users",
        json!({"username": "bob", "password": "bobpassword"}),
    )
    .await;
    t.login("bob", "bobpassword").await;
    let (s, b, _) = t.raw("GET", uri, Body::empty(), &[]).await;
    assert_eq!(s, StatusCode::NOT_FOUND, "{}", String::from_utf8_lossy(&b));
}
