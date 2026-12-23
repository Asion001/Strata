//! Image previews in two size tiers, for images and camera RAW files.
//!
//! - `S`: grid and list tiles (short edge 320 px, long edge at most 960).
//! - `M`: the viewer (fits 2048 × 2048).
//!
//! RAW files are never decoded: the JPEG the camera embedded is used
//! (`raw`), and only its bytes are read. Previews are cached on local disk,
//! keyed by content where the content has a reliable identity, so a moved
//! or renamed file keeps its previews. Generation is bounded (one job per
//! CPU, one decode per preview however many ask at once), and the cache is
//! pruned to a size cap by the hourly background job.
//!
//! `render` is the API other front ends use (the HTTP route below, and the
//! Nextcloud-compatible preview endpoint); `respond` adds HTTP caching.

pub mod raw;

use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use axum::body::Body;
use axum::extract::{Query, State};
use axum::http::StatusCode;
use axum::http::header::{self, HeaderMap, HeaderValue};
use axum::response::{IntoResponse, Response};
use futures::StreamExt;
use serde::Deserialize;
use strata_storage::paths;
use tokio::sync::{Mutex, Semaphore};

use crate::auth::AuthUser;
use crate::error::{ApiError, ApiResult, bad};
use crate::mounts::{self, Mount};
use crate::state::AppState;
use crate::vfs::{self, Node};

/// Largest ordinary image we decode.
pub const MAX_SOURCE: i64 = 64 * 1024 * 1024;
/// Largest RAW file we take a preview from (only part of it is read).
pub const MAX_RAW: i64 = 2 * 1024 * 1024 * 1024;
/// Bump when the output of `render` changes, so old cache entries go unused.
const RENDER_VERSION: u32 = 1;
const STRIPES: usize = 64;

pub const RAW_EXTS: &[&str] = &[
    "cr2", "cr3", "nef", "nrw", "arw", "srf", "sr2", "raf", "orf", "rw2", "rwl", "pef", "dng",
    "srw",
];
const IMAGE_EXTS: &[&str] = &["jpg", "jpeg", "png", "gif", "webp", "bmp", "tif", "tiff"];

fn ext(name: &str) -> String {
    name.rsplit_once('.')
        .map(|(_, e)| e.to_ascii_lowercase())
        .unwrap_or_default()
}

pub fn is_raw(name: &str) -> bool {
    RAW_EXTS.contains(&ext(name).as_str())
}

/// Files `render` makes previews of.
pub fn is_previewable(name: &str) -> bool {
    let e = ext(name);
    IMAGE_EXTS.contains(&e.as_str()) || RAW_EXTS.contains(&e.as_str())
}

/// Whether a file of this name and size can get a preview (a listing can
/// say so without reading it).
pub fn can_preview(name: &str, size: i64) -> bool {
    is_previewable(name) && size <= if is_raw(name) { MAX_RAW } else { MAX_SOURCE }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tier {
    S,
    M,
}

impl Tier {
    /// From the query: `tier=s|m`, or the older `size` (≤ 512 is S).
    pub fn from_query(tier: Option<&str>, size: Option<u32>) -> ApiResult<Tier> {
        match (tier, size) {
            (Some("s"), _) => Ok(Tier::S),
            (Some("m"), _) => Ok(Tier::M),
            (Some(_), _) => Err(bad("tier must be s or m")),
            (None, Some(s)) if s > 512 => Ok(Tier::M),
            (None, _) => Ok(Tier::S),
        }
    }

    fn name(self) -> &'static str {
        match self {
            Tier::S => "s",
            Tier::M => "m",
        }
    }

    /// The long edge an embedded RAW preview should have for this tier.
    fn want_long(self) -> u32 {
        match self {
            Tier::S => 640,
            Tier::M => 2048,
        }
    }

    /// Output size for a `w` × `h` picture (never larger than it).
    pub fn fit(self, w: u32, h: u32) -> (u32, u32) {
        let (w, h) = (w.max(1), h.max(1));
        let (short, long) = (w.min(h) as f64, w.max(h) as f64);
        let scale = match self {
            Tier::S => (320.0 / short).min(960.0 / long),
            Tier::M => 2048.0 / long,
        }
        .min(1.0);
        let r = |v: u32| ((v as f64 * scale).round() as u32).max(1);
        (r(w), r(h))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Format {
    WebP,
    Jpeg,
}

impl Format {
    pub fn content_type(self) -> &'static str {
        match self {
            Format::WebP => "image/webp",
            Format::Jpeg => "image/jpeg",
        }
    }
    fn ext(self) -> &'static str {
        match self {
            Format::WebP => "webp",
            Format::Jpeg => "jpg",
        }
    }
}

/// A rendered preview.
pub struct Preview {
    pub bytes: Vec<u8>,
    pub content_type: &'static str,
    /// Cache key (hex), stable for this content, tier and format.
    pub key: String,
}

/// Limits shared by all preview requests (in `AppState`).
pub struct Limits {
    /// Previews being made at once.
    workers: Arc<Semaphore>,
    /// Background warming: one at a time, so requests always come first.
    background: Arc<Semaphore>,
    /// One generation per cache key at a time (striped).
    stripes: Vec<Mutex<()>>,
}

impl Limits {
    pub fn new(workers: usize) -> Self {
        Limits {
            workers: Arc::new(Semaphore::new(workers.max(1))),
            background: Arc::new(Semaphore::new(1)),
            stripes: (0..STRIPES).map(|_| Mutex::new(())).collect(),
        }
    }

    fn stripe(&self, key: &str) -> &Mutex<()> {
        let n = u8::from_str_radix(key.get(..2).unwrap_or("00"), 16).unwrap_or(0) as usize;
        &self.stripes[n % STRIPES]
    }
}

/// The identity of a file's content, when it has a reliable one: the file
/// hash in a hashed volume, or a backend ETag that is an MD5 of the content
/// (32 hex digits, as S3 gives for single-part uploads). Any other ETag may
/// be made from size and mtime (ours, or a server's like Apache's), which
/// two different files can share, so those keys also carry the path.
fn content_identity(node: &Node) -> Option<&str> {
    let tag = node.etag.as_deref()?;
    if node.chunks.is_some() {
        return Some(tag);
    }
    let bare = tag.trim_matches('"');
    let md5 =
        !tag.starts_with("W/") && bare.len() == 32 && bare.bytes().all(|b| b.is_ascii_hexdigit());
    md5.then_some(tag)
}

/// The cache key of a preview.
pub fn cache_key(volume_id: i64, rel: &str, node: &Node, tier: Tier, format: Format) -> String {
    let who = match content_identity(node) {
        Some(id) => format!("c|{volume_id}|{id}|{}", node.size),
        None => format!(
            "p|{volume_id}|{rel}|{}|{}",
            node.etag.as_deref().unwrap_or(""),
            node.size
        ),
    };
    let s = format!("{RENDER_VERSION}|{who}|{}|{}", tier.name(), format.ext());
    blake3::hash(s.as_bytes()).to_hex().to_string()
}

fn cache_dir(st: &AppState) -> PathBuf {
    st.cfg.data_dir.join("previews")
}

/// Where an image's placeholder is kept: beside its S preview (the WebP
/// one, whatever format was asked for).
fn hash_path(st: &AppState, volume_id: i64, rel: &str, node: &Node) -> PathBuf {
    let key = cache_key(volume_id, rel, node, Tier::S, Format::WebP);
    cache_path(st, &key, Format::WebP).with_extension("th")
}

fn cache_path(st: &AppState, key: &str, format: Format) -> PathBuf {
    cache_dir(st)
        .join(&key[..2])
        .join(format!("{key}.{}", format.ext()))
}

/// A file through `vfs` as a `raw::RangeSource`.
struct VfsSource<'a> {
    st: &'a AppState,
    m: &'a Mount,
    rel: &'a str,
    node: &'a Node,
}

impl raw::RangeSource for VfsSource<'_> {
    fn size(&self) -> u64 {
        self.node.size.max(0) as u64
    }

    async fn read_at(&mut self, offset: u64, len: usize) -> io::Result<Vec<u8>> {
        let size = self.size();
        let start = offset.min(size);
        let end = start.saturating_add(len as u64).min(size);
        if start == end {
            return Ok(Vec::new());
        }
        let mut s = vfs::read_stream(self.st, self.m, self.rel, self.node, start, end)
            .await
            .map_err(|e| io::Error::other(e.to_string()))?;
        let mut out = Vec::with_capacity((end - start) as usize);
        while let Some(b) = s.next().await {
            out.extend_from_slice(&b?);
        }
        Ok(out)
    }
}

/// Make (or fetch from the cache) a preview of a file.
pub async fn render(
    st: &AppState,
    m: &Mount,
    rel: &str,
    node: &Node,
    tier: Tier,
    format: Format,
) -> ApiResult<Preview> {
    if node.is_dir || !is_previewable(&node.name) {
        return Err(bad("no preview for this file"));
    }
    let raw = is_raw(&node.name);
    if !can_preview(&node.name, node.size) {
        return Err(bad("file too large for a preview"));
    }
    let key = cache_key(m.volume_id, rel, node, tier, format);
    let path = cache_path(st, &key, format);
    let done = |bytes| Preview {
        bytes,
        content_type: format.content_type(),
        key: key.clone(),
    };
    let not_before = coarse_cutoff(node);
    if let Some(b) = read_cached(&path, not_before).await {
        return Ok(done(b));
    }
    let _flight = st.previews.stripe(&key).lock().await;
    // Made meanwhile by the request we waited for?
    if let Some(b) = read_cached(&path, not_before).await {
        return Ok(done(b));
    }
    // A file already found to have no preview isn't read again for a day
    // (a changed file has another key).
    let none = path.with_extension("none");
    if fresh(&none, Duration::from_secs(86400), not_before).await {
        return Err(bad("no preview for this file"));
    }
    let _permit = st
        .previews
        .workers
        .acquire()
        .await
        .map_err(|e| ApiError::Internal(e.into()))?;
    // (Stamped with when the read started: bytes read before a rewrite
    // within the second must not count as made after it.)
    let stamp = not_before.map(|_| SystemTime::now());
    match make(st, m, rel, node, raw, tier, format).await {
        Ok((out, hash)) => {
            if let Some(h) = hash {
                write_cached(&hash_path(st, m.volume_id, rel, node), &h, stamp).await;
            }
            write_cached(&path, &out, stamp).await;
            Ok(done(out))
        }
        Err(e @ ApiError::BadRequest(_)) => {
            write_cached(&none, b"", stamp).await;
            Err(e)
        }
        Err(e) => Err(e),
    }
}

/// Whether `p` was written within `within`, and not before `not_before`.
async fn fresh(p: &Path, within: Duration, not_before: Option<SystemTime>) -> bool {
    tokio::fs::metadata(p)
        .await
        .and_then(|m| m.modified())
        .ok()
        .filter(|&t| not_before.is_none_or(|nb| t >= nb))
        .and_then(|t| t.elapsed().ok())
        .is_some_and(|age| age < within)
}

/// Read the source and encode the preview (no caching).
async fn make(
    st: &AppState,
    m: &Mount,
    rel: &str,
    node: &Node,
    raw: bool,
    tier: Tier,
    format: Format,
) -> ApiResult<(Vec<u8>, Option<Vec<u8>>)> {
    let (source, orientation) = if raw {
        let mut src = VfsSource { st, m, rel, node };
        let found = raw::extract(&mut src, tier.want_long())
            .await
            .map_err(crate::error::read_error)?
            .ok_or_else(|| bad("this RAW file has no embedded preview"))?;
        (found.jpeg, found.orientation)
    } else {
        let mut s = vfs::read_stream(st, m, rel, node, 0, node.size as u64).await?;
        let mut src = Vec::with_capacity(node.size as usize);
        while let Some(b) = s.next().await {
            src.extend_from_slice(&b.map_err(crate::error::read_error)?);
        }
        (src, None)
    };
    tokio::task::spawn_blocking(move || {
        let (out, img) = decode_and_encode(&source, orientation, tier, format)?;
        Ok::<_, anyhow::Error>((out, (tier == Tier::S).then(|| placeholder(&img))))
    })
    .await
    .map_err(|e| ApiError::Internal(e.into()))?
    .map_err(|e| bad(format!("cannot decode image: {e}")))
}

/// A cached preview, unless it was written before `not_before`.
async fn read_cached(path: &Path, not_before: Option<SystemTime>) -> Option<Vec<u8>> {
    if let Some(nb) = not_before {
        let written = tokio::fs::metadata(path).await.ok()?.modified().ok()?;
        if written < nb {
            return None;
        }
    }
    let b = tokio::fs::read(path).await.ok()?;
    // Mark it used (for pruning), at most once a day per file.
    let p = path.to_path_buf();
    tokio::task::spawn_blocking(move || touch(&p, Duration::from_secs(86400)));
    Some(b)
}

fn touch(p: &Path, older_than: Duration) {
    let stale = std::fs::metadata(p)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.elapsed().ok())
        .is_some_and(|age| age >= older_than);
    if stale && let Ok(f) = std::fs::File::options().write(true).open(p) {
        let _ = f.set_modified(SystemTime::now());
    }
}

/// When a coarse version's second ends: a cached preview counts only if
/// made after it, since a same-size rewrite within that second keeps the
/// version (and so the key). None when the version isn't coarse, or has no
/// real mtime (our tag ends in `-0`; the node's mtime is then the time of
/// the listing, which would make every preview too old).
fn coarse_cutoff(node: &Node) -> Option<SystemTime> {
    let no_mtime = node
        .etag
        .as_deref()
        .is_some_and(|t| t.trim_matches('"').ends_with("-0"));
    (vfs::is_coarse(node) && !no_mtime)
        .then(|| SystemTime::from(node.mtime) + Duration::from_secs(1))
}

/// Write a cache file atomically, with `stamp` as its mtime if given.
async fn write_cached(path: &Path, bytes: &[u8], stamp: Option<SystemTime>) {
    let Some(dir) = path.parent() else { return };
    tokio::fs::create_dir_all(dir).await.ok();
    let tmp = path.with_extension(format!("tmp{}", rand::random::<u32>()));
    let stamped = |t: SystemTime| {
        std::fs::File::options()
            .write(true)
            .open(&tmp)
            .and_then(|f| f.set_modified(t))
            .is_ok()
    };
    let ok = tokio::fs::write(&tmp, bytes).await.is_ok()
        && stamp.is_none_or(stamped)
        && tokio::fs::rename(&tmp, path).await.is_ok();
    if !ok {
        let _ = tokio::fs::remove_file(&tmp).await;
    }
}

/// Decode, orient, resize and encode. `fallback_orientation` (the RAW
/// container's) is used when the image itself records none.
pub fn encode(
    source: &[u8],
    fallback_orientation: Option<u16>,
    tier: Tier,
    format: Format,
) -> anyhow::Result<Vec<u8>> {
    decode_and_encode(source, fallback_orientation, tier, format).map(|(out, _)| out)
}

/// `encode`, also returning the sized image (for the placeholder).
fn decode_and_encode(
    source: &[u8],
    fallback_orientation: Option<u16>,
    tier: Tier,
    format: Format,
) -> anyhow::Result<(Vec<u8>, image::DynamicImage)> {
    use image::{DynamicImage, ImageDecoder, ImageReader, metadata::Orientation};
    let mut dec = ImageReader::new(io::Cursor::new(source))
        .with_guessed_format()?
        .into_decoder()?;
    let mut orientation = dec.orientation().unwrap_or(Orientation::NoTransforms);
    if orientation == Orientation::NoTransforms
        && let Some(o) = fallback_orientation.and_then(|o| Orientation::from_exif(o as u8))
    {
        orientation = o;
    }
    let img = DynamicImage::from_decoder(dec)?;
    let (w, h) = tier.fit(img.width(), img.height());
    let mut img = if (w, h) == (img.width(), img.height()) {
        img
    } else {
        img.thumbnail_exact(w, h)
    };
    img.apply_orientation(orientation);
    Ok((encode_image(&img, tier, format)?, img))
}

/// Encode an already sized image.
fn encode_image(img: &image::DynamicImage, tier: Tier, format: Format) -> anyhow::Result<Vec<u8>> {
    let mut out = Vec::new();
    match format {
        Format::WebP => {
            let q = if tier == Tier::S { 75.0 } else { 80.0 };
            let mem = if img.color().has_alpha() {
                let rgba = img.to_rgba8();
                webp::Encoder::from_rgba(&rgba, rgba.width(), rgba.height()).encode(q)
            } else {
                let rgb = img.to_rgb8();
                webp::Encoder::from_rgb(&rgb, rgb.width(), rgb.height()).encode(q)
            };
            out.extend_from_slice(&mem);
        }
        Format::Jpeg => {
            image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, 80)
                .encode_image(&img.to_rgb8())?;
        }
    }
    Ok(out)
}

/// The ThumbHash of an image (about 25 bytes): a blurred colour sketch the
/// web app paints until the preview has loaded.
pub fn placeholder(img: &image::DynamicImage) -> Vec<u8> {
    let small = img.thumbnail(100, 100).to_rgba8();
    thumbhash::rgba_to_thumb_hash(
        small.width() as usize,
        small.height() as usize,
        small.as_raw(),
    )
}

/// A preview as an HTTP response. `v` is the version the client asked for
/// (the file's ETag from its listing): when it is the current one and the
/// version is reliable, the response may be cached for good, since a
/// changed file is asked for under a new URL.
pub async fn respond(
    st: &AppState,
    m: &Mount,
    rel: &str,
    node: &Node,
    (tier, format): (Tier, Format),
    v: Option<&str>,
    headers: &HeaderMap,
) -> ApiResult<Response> {
    if node.is_dir || !is_previewable(&node.name) {
        return Err(bad("no preview for this file"));
    }
    let key = cache_key(m.volume_id, rel, node, tier, format);
    let etag = format!("\"p{}\"", &key[..24]);
    let immutable = v.is_some() && v == node.etag.as_deref() && !vfs::is_coarse(node);
    let cache_control = HeaderValue::from_static(if immutable {
        "private, max-age=31536000, immutable"
    } else {
        "private, no-cache"
    });
    let etag_value = HeaderValue::from_str(&etag).map_err(|e| ApiError::Internal(e.into()))?;
    // (Never for a coarse version: its key can outlive a rewrite.)
    if !vfs::is_coarse(node)
        && headers
            .get(header::IF_NONE_MATCH)
            .is_some_and(|v| v.as_bytes() == etag.as_bytes())
    {
        let mut resp = StatusCode::NOT_MODIFIED.into_response();
        let h = resp.headers_mut();
        crate::safe::protect(h);
        h.insert(header::ETAG, etag_value);
        h.insert(header::CACHE_CONTROL, cache_control);
        return Ok(resp);
    }
    let p = render(st, m, rel, node, tier, format).await?;
    let mut resp = Response::new(Body::from(p.bytes));
    let h = resp.headers_mut();
    crate::safe::protect(h);
    h.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static(p.content_type),
    );
    h.insert(header::CACHE_CONTROL, cache_control);
    h.insert(header::ETAG, etag_value);
    Ok(resp)
}

#[derive(Deserialize)]
pub struct FolderQuery {
    pub path: String,
}

/// `GET /api/files/placeholders?path=<folder>`: the placeholders kept for
/// the folder's images, `{"hashes": {"<name>": "<base64>"}}`. Only the
/// cache is read (an image gets one when its S preview is made), so this
/// stays cheap, and a folder that hasn't changed answers 304.
pub async fn placeholders(
    State(st): State<AppState>,
    AuthUser(u): AuthUser,
    Query(q): Query<FolderQuery>,
    headers: HeaderMap,
) -> ApiResult<Response> {
    use base64::Engine;
    let path = paths::normalize(&q.path)?;
    let (m, entries) = vfs::list(&st, u.id, &path).await?;
    let (_, rel) = mounts::resolve(&st, u.id, &path).await?;
    let hashed = m.is_hashed();
    let wanted = entries
        .into_iter()
        .filter(|e| !e.is_dir && e.mount_id.is_none() && can_preview(&e.name, e.size))
        .map(|e| {
            let node = Node {
                name: e.name,
                is_dir: false,
                size: e.size,
                mtime: e.mtime,
                etag: e.etag,
                chunks: hashed.then(Vec::new),
                chunk_sizes: hashed.then(Vec::new),
            };
            let p = hash_path(&st, m.volume_id, &paths::join(&rel, &node.name), &node);
            // (A coarse version: as for the preview, a hash written before
            // the file's last second may be the old content's.)
            let not_before = coarse_cutoff(&node);
            (node.name, p, not_before)
        });
    let found: Vec<(String, Vec<u8>)> = futures::stream::iter(wanted)
        .map(|(name, p, nb)| async move { read_cached(&p, nb).await.map(|h| (name, h)) })
        .buffer_unordered(16)
        .filter_map(|x| async move { x })
        .collect()
        .await;
    let hashes: std::collections::BTreeMap<String, String> = found
        .into_iter()
        .filter(|(_, h)| !h.is_empty())
        .map(|(n, h)| (n, base64::engine::general_purpose::STANDARD.encode(h)))
        .collect();
    let body = serde_json::to_vec(&serde_json::json!({ "hashes": hashes }))
        .map_err(|e| ApiError::Internal(e.into()))?;
    let etag = format!("\"h{}\"", &blake3::hash(&body).to_hex()[..24]);
    let not_modified = headers
        .get(header::IF_NONE_MATCH)
        .is_some_and(|v| v.as_bytes() == etag.as_bytes());
    let mut resp = if not_modified {
        StatusCode::NOT_MODIFIED.into_response()
    } else {
        Response::new(Body::from(body))
    };
    let h = resp.headers_mut();
    crate::safe::protect(h);
    if !not_modified {
        h.insert(
            header::CONTENT_TYPE,
            HeaderValue::from_static("application/json"),
        );
    }
    h.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("private, no-cache"),
    );
    h.insert(
        header::ETAG,
        HeaderValue::from_str(&etag).map_err(|e| ApiError::Internal(e.into()))?,
    );
    Ok(resp)
}

#[derive(Deserialize)]
pub struct ThumbQuery {
    pub path: String,
    pub size: Option<u32>,
    pub tier: Option<String>,
    pub v: Option<String>,
}

pub async fn get(
    State(st): State<AppState>,
    AuthUser(u): AuthUser,
    Query(q): Query<ThumbQuery>,
    headers: HeaderMap,
) -> ApiResult<Response> {
    let tier = Tier::from_query(q.tier.as_deref(), q.size)?;
    let path = paths::normalize(&q.path)?;
    let (m, rel) = mounts::resolve(&st, u.id, &path).await?;
    let node = vfs::stat(&st, &m, &rel).await?;
    respond(
        &st,
        &m,
        &rel,
        &node,
        (tier, Format::WebP),
        q.v.as_deref(),
        &headers,
    )
    .await
}

/// Make the S preview of a file a user just saved, in the background (one
/// at a time, so it never slows down previews someone is waiting for).
pub fn warm(st: &AppState, user_id: i64, path: String) {
    if !is_previewable(&path) {
        return;
    }
    let st = st.clone();
    tokio::spawn(async move {
        let Ok(_slot) = st.previews.background.clone().acquire_owned().await else {
            return;
        };
        let r = async {
            let (m, rel) = mounts::resolve(&st, user_id, &path).await?;
            let node = vfs::stat(&st, &m, &rel).await?;
            render(&st, &m, &rel, &node, Tier::S, Format::WebP).await
        }
        .await;
        if let Err(e) = r {
            tracing::debug!("preview warm-up of an upload failed: {e}");
        }
    });
}

/// Prune the cache hourly (started by `main`).
pub async fn run_pruner(st: AppState) {
    let mut t = tokio::time::interval(Duration::from_secs(3600));
    loop {
        t.tick().await;
        let n = prune(&st, st.cfg.preview_cache_mb.saturating_mul(1024 * 1024)).await;
        if n > 0 {
            tracing::info!("pruned {n} cached previews");
        }
    }
}

/// Delete the least recently used previews until the cache is under 90% of
/// `cap` bytes. Returns the number of files removed.
pub async fn prune(st: &AppState, cap: u64) -> usize {
    let dir = cache_dir(st);
    let legacy = st.cfg.data_dir.join("thumbs");
    tokio::task::spawn_blocking(move || {
        // The cache of earlier versions.
        let _ = std::fs::remove_dir_all(&legacy);
        prune_dir(&dir, cap)
    })
    .await
    .unwrap_or(0)
}

fn prune_dir(dir: &Path, cap: u64) -> usize {
    let mut files = Vec::new();
    let mut total = 0u64;
    for sub in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        for f in std::fs::read_dir(sub.path())
            .into_iter()
            .flatten()
            .flatten()
        {
            let Ok(meta) = f.metadata() else { continue };
            if !meta.is_file() {
                continue;
            }
            let t = meta.modified().unwrap_or(SystemTime::UNIX_EPOCH);
            // Temporary files of writes that never finished.
            let tmp = f
                .path()
                .extension()
                .is_some_and(|e| e.to_string_lossy().starts_with("tmp"));
            if tmp && t.elapsed().is_ok_and(|a| a > Duration::from_secs(3600)) {
                let _ = std::fs::remove_file(f.path());
                continue;
            }
            total += meta.len();
            files.push((t, meta.len(), f.path()));
        }
    }
    if total <= cap {
        return 0;
    }
    files.sort_by_key(|(t, _, _)| *t);
    let target = cap / 10 * 9;
    let mut removed = 0;
    for (_, len, p) in files {
        if total <= target {
            break;
        }
        if std::fs::remove_file(&p).is_ok() {
            total -= len;
            removed += 1;
        }
    }
    removed
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Utc;

    fn node(name: &str, etag: Option<&str>, size: i64, hashed: bool) -> Node {
        Node {
            name: name.into(),
            is_dir: false,
            size,
            mtime: Utc::now(),
            etag: etag.map(str::to_string),
            chunks: hashed.then(Vec::new),
            chunk_sizes: hashed.then(Vec::new),
        }
    }

    #[test]
    fn previewable_names() {
        for n in [
            "a.JPG", "b.cr3", "c.NEF", "d.dng", "e.webp", "f.ARW", "g.raf",
        ] {
            assert!(is_previewable(n), "{n}");
        }
        for n in ["a.txt", "noext", "x.svg", "y.heic"] {
            assert!(!is_previewable(n), "{n}");
        }
        assert!(is_raw("x.Cr2") && !is_raw("x.jpg"));
    }

    #[test]
    fn tiers_from_query_and_sizes() {
        assert_eq!(Tier::from_query(Some("m"), Some(10)).unwrap(), Tier::M);
        assert_eq!(Tier::from_query(Some("s"), None).unwrap(), Tier::S);
        assert!(Tier::from_query(Some("x"), None).is_err());
        assert_eq!(Tier::from_query(None, Some(1024)).unwrap(), Tier::M);
        assert_eq!(Tier::from_query(None, Some(128)).unwrap(), Tier::S);
        assert_eq!(Tier::from_query(None, None).unwrap(), Tier::S);
        assert_eq!(Tier::S.fit(6000, 4000), (480, 320));
        assert_eq!(Tier::S.fit(4000, 6000), (320, 480));
        assert_eq!(
            Tier::S.fit(9000, 1000),
            (960, 107),
            "panoramas cap the long edge"
        );
        assert_eq!(Tier::S.fit(200, 100), (200, 100), "never upscale");
        assert_eq!(Tier::M.fit(6000, 4000), (2048, 1365));
        assert_eq!(Tier::M.fit(1000, 800), (1000, 800));
        assert_eq!(Tier::M.fit(0, 0), (1, 1));
    }

    #[test]
    fn content_identity_rules() {
        let id = |tag: Option<&str>, hashed: bool| {
            content_identity(&node("a", tag, 16, hashed)).map(str::to_string)
        };
        assert_eq!(id(Some("h1"), true).as_deref(), Some("h1"));
        let md5 = "\"0123456789abcdef0123456789ABCDEF\"";
        assert_eq!(id(Some(md5), false).as_deref(), Some(md5));
        assert_eq!(id(Some(&format!("W/{md5}")), false), None);
        // size-mtime tags: ours, and quoted ones like Apache's
        assert_eq!(id(Some("10-1a2b"), false), None);
        assert_eq!(id(Some("\"10-5f3e2a1b\""), false), None);
        // S3 multipart: not an MD5 of the content
        assert_eq!(
            id(Some("\"0123456789abcdef0123456789abcdef-3\""), false),
            None
        );
        assert_eq!(id(None, false), None);
    }

    #[test]
    fn cache_keys_follow_content_or_path() {
        let hashed = node("a.jpg", Some("h1"), 5, true);
        // moved/renamed: same key
        assert_eq!(
            cache_key(1, "x/a.jpg", &hashed, Tier::S, Format::WebP),
            cache_key(1, "y/b.jpg", &hashed, Tier::S, Format::WebP)
        );
        assert_ne!(
            cache_key(1, "x/a.jpg", &hashed, Tier::S, Format::WebP),
            cache_key(1, "x/a.jpg", &hashed, Tier::M, Format::WebP)
        );
        assert_ne!(
            cache_key(1, "x/a.jpg", &hashed, Tier::S, Format::WebP),
            cache_key(1, "x/a.jpg", &hashed, Tier::S, Format::Jpeg)
        );
        assert_ne!(
            cache_key(1, "x/a.jpg", &hashed, Tier::S, Format::WebP),
            cache_key(2, "x/a.jpg", &hashed, Tier::S, Format::WebP),
            "volumes never share"
        );
        // synthesized raw tags keep the path
        let local = node("a.jpg", Some("5-3b9aca00"), 5, false);
        assert_ne!(
            cache_key(1, "x/a.jpg", &local, Tier::S, Format::WebP),
            cache_key(1, "y/a.jpg", &local, Tier::S, Format::WebP)
        );
    }

    fn photo(w: u32, h: u32, orientation: Option<u16>) -> Vec<u8> {
        // a JPEG with an EXIF orientation, when given
        let j = raw::tests::jpeg(w, h);
        let Some(o) = orientation else { return j };
        let mut tiff = b"MM\0*\0\0\0\x08\0\x01".to_vec();
        tiff.extend([0x01, 0x12, 0, 3, 0, 0, 0, 1, 0, o as u8, 0, 0, 0, 0, 0, 0]);
        let mut app1 = b"Exif\0\0".to_vec();
        app1.extend(tiff);
        let mut out = vec![0xFF, 0xD8, 0xFF, 0xE1];
        out.extend(((app1.len() + 2) as u16).to_be_bytes());
        out.extend(app1);
        out.extend(&j[2..]);
        out
    }

    fn dims(b: &[u8]) -> (u32, u32) {
        let img = image::load_from_memory(b).unwrap();
        (img.width(), img.height())
    }

    #[test]
    fn encode_sizes_orients_and_formats() {
        let src = photo(1200, 800, None);
        let s = encode(&src, None, Tier::S, Format::WebP).unwrap();
        assert_eq!(&s[8..12], b"WEBP");
        assert_eq!(dims(&s), (480, 320));
        // the container's orientation when the image has none
        let r = encode(&src, Some(6), Tier::S, Format::Jpeg).unwrap();
        assert_eq!(dims(&r), (320, 480));
        // the image's own orientation wins
        let own = photo(1200, 800, Some(8));
        assert_eq!(
            dims(&encode(&own, Some(1), Tier::M, Format::Jpeg).unwrap()),
            (800, 1200)
        );
        // a bad container value is ignored
        assert_eq!(
            dims(&encode(&src, Some(77), Tier::M, Format::WebP).unwrap()),
            (1200, 800)
        );
        // alpha survives in WebP
        let mut png = Vec::new();
        image::RgbaImage::from_pixel(10, 10, image::Rgba([1, 2, 3, 128]))
            .write_to(&mut io::Cursor::new(&mut png), image::ImageFormat::Png)
            .unwrap();
        let w = encode(&png, None, Tier::S, Format::WebP).unwrap();
        assert!(image::load_from_memory(&w).unwrap().color().has_alpha());
        assert!(encode(b"nope", None, Tier::S, Format::WebP).is_err());
    }

    #[test]
    fn prune_removes_oldest_first_and_stale_temp_files() {
        let dir = tempfile::tempdir().unwrap();
        let sub = dir.path().join("ab");
        std::fs::create_dir_all(&sub).unwrap();
        let now = SystemTime::now();
        for i in 0..10u64 {
            let p = sub.join(format!("f{i}.webp"));
            std::fs::write(&p, vec![0u8; 100]).unwrap();
            let f = std::fs::File::options().write(true).open(&p).unwrap();
            f.set_modified(now - Duration::from_secs(1000 * (10 - i)))
                .unwrap();
        }
        let tmp = sub.join("x.tmp1");
        std::fs::write(&tmp, b"partial").unwrap();
        std::fs::File::options()
            .write(true)
            .open(&tmp)
            .unwrap()
            .set_modified(now - Duration::from_secs(7200))
            .unwrap();
        std::fs::write(dir.path().join("stray"), b"not a dir").unwrap();
        assert_eq!(prune_dir(dir.path(), 2000), 0, "under the cap");
        assert!(!tmp.exists());
        assert_eq!(prune_dir(dir.path(), 500), 6);
        let left: Vec<_> = std::fs::read_dir(&sub)
            .unwrap()
            .flatten()
            .map(|e| e.file_name())
            .collect();
        assert_eq!(left.len(), 4);
        assert!(sub.join("f9.webp").exists() && !sub.join("f0.webp").exists());
        assert_eq!(prune_dir(&dir.path().join("missing"), 1), 0);
    }

    #[tokio::test]
    async fn coarse_versions_need_a_preview_made_after_their_second() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("a.webp");
        std::fs::write(&p, b"x").unwrap();
        let written = std::fs::metadata(&p).unwrap().modified().unwrap();
        let day = Duration::from_secs(86400);
        let before = Some(written - Duration::from_secs(1));
        let after = Some(written + Duration::from_secs(1));
        assert_eq!(read_cached(&p, None).await.as_deref(), Some(&b"x"[..]));
        assert!(read_cached(&p, before).await.is_some());
        assert!(read_cached(&p, after).await.is_none());
        assert!(
            read_cached(&dir.path().join("missing"), before)
                .await
                .is_none()
        );
        assert!(fresh(&p, day, None).await && fresh(&p, day, before).await);
        assert!(!fresh(&p, day, after).await);
        // Which nodes wait: ours with whole seconds; not hashed ones, and not
        // ours without an mtime (whose node mtime is just now).
        let whole = format!("{:x}-{:x}", 16, 1_700_000_000u128 * 1_000_000_000);
        let n = node("a.jpg", Some(&whole), 16, false);
        assert_eq!(
            coarse_cutoff(&n),
            Some(SystemTime::from(n.mtime) + Duration::from_secs(1))
        );
        assert_eq!(coarse_cutoff(&node("a.jpg", Some("10-0"), 16, false)), None);
        assert_eq!(coarse_cutoff(&node("a.jpg", Some("h1"), 16, true)), None);
        // A preview is stamped with when its read started.
        let q = dir.path().join("ab").join("b.webp");
        let started = written - Duration::from_secs(5);
        write_cached(&q, b"y", Some(started)).await;
        let got = std::fs::metadata(&q).unwrap().modified().unwrap();
        assert_eq!(got, started);
        assert!(
            read_cached(&q, Some(started + Duration::from_secs(1)))
                .await
                .is_none()
        );
        write_cached(&q, b"z", None).await;
        assert!(
            read_cached(&q, Some(started + Duration::from_secs(1)))
                .await
                .is_some()
        );
    }

    #[test]
    fn touch_refreshes_only_old_files() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("a");
        std::fs::write(&p, b"x").unwrap();
        let old = SystemTime::now() - Duration::from_secs(10 * 86400);
        std::fs::File::options()
            .write(true)
            .open(&p)
            .unwrap()
            .set_modified(old)
            .unwrap();
        touch(&p, Duration::from_secs(86400));
        let t = std::fs::metadata(&p).unwrap().modified().unwrap();
        assert!(t.elapsed().unwrap() < Duration::from_secs(60));
        touch(&dir.path().join("missing"), Duration::ZERO);
    }

    #[test]
    fn stripes_spread_keys() {
        let l = Limits::new(0);
        assert!(std::ptr::eq(l.stripe("00ff"), l.stripe("40aa")));
        assert!(!std::ptr::eq(l.stripe("01"), l.stripe("02")));
        assert!(std::ptr::eq(l.stripe("zz"), l.stripe("00")));
    }
}
