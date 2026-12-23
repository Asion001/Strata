//! WebDAV's changes: upload, new folder, delete, move and copy. All of it
//! goes the same ways as the web app's (`conflicts`, `uploads::save`,
//! `vfs`), so names in use, the trash, share links and the journal are
//! treated alike.
//!
//! An upload is received whole and checked first, and only then becomes a
//! file: one that breaks off, or isn't what the app says it is, changes
//! nothing. (Nor does a slow phone hold up other writes meanwhile.)

use axum::body::Body;
use axum::http::header::{
    CONTENT_LENGTH, CONTENT_RANGE, ETAG, HeaderName, HeaderValue, IF_MATCH, IF_NONE_MATCH,
};
use axum::http::{HeaderMap, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use bytes::Bytes;
use chrono::{DateTime, Utc};
use futures::StreamExt;
use strata_storage::paths;
use tokio::io::AsyncWriteExt;

use super::dav::{id_of, not_allowed, target};
use crate::auth::{User, random_token};
use crate::conflicts::{self, OnConflict, Source};
use crate::error::{ApiError, ApiResult, bad, conflict, io_error};
use crate::mounts::{self, Mount};
use crate::state::AppState;
use crate::uploads::{self, Arrival, Content};
use crate::vfs::{self, Expect};

/// `PUT`: a whole file, new or over the one that is there.
pub async fn put(
    st: &AppState,
    u: &User,
    path: &str,
    headers: &HeaderMap,
    body: Body,
) -> ApiResult<Response> {
    let (m, rel) = mounts::resolve(st, u.id, path).await?;
    if rel.is_empty() {
        return Ok(not_allowed());
    }
    let when = Precondition::of(headers)?;
    // (A part would replace the whole.)
    if headers.contains_key(CONTENT_RANGE) {
        return Err(bad(
            "a file is uploaded whole; Content-Range isn't supported",
        ));
    }
    // Refused before the content is sent, where possible.
    vfs::ensure_writable(st, &m).await?;
    let make_parent = flag(headers, "x-nc-webdav-auto-mkcol");
    if !make_parent {
        vfs::check_parent(st, u.id, path).await?;
    }
    match vfs::stat(st, &m, &rel).await {
        Ok(n) if n.is_dir => return Err(conflict("a folder with that name already exists")),
        Ok(n) => {
            when.check(Some(&n))?;
        }
        Err(ApiError::NotFound) => when.check(None)?,
        Err(e) => return Err(e),
    }
    let mtime = mtime(headers);
    let (content, staged) = receive(st, &m, headers, body).await?;
    if make_parent && let Some((parent, _)) = paths::split(path) {
        vfs::mkdir_p(st, u.id, parent).await?;
    }
    let new = Arrival {
        volume: m.volume_id,
        content,
        how: vfs::How { mtime, make_parent },
    };
    let (mode, replacing) = match when {
        Precondition::None => (OnConflict::Replace, None),
        Precondition::There => (OnConflict::Replace, Some(Expect::Present)),
        Precondition::New => (OnConflict::Fail, None),
        Precondition::Version(v) => (OnConflict::Replace, Some(Expect::Version(vfs::etag_of(&v)))),
    };
    let (user, to, state) = (u.id, path.to_string(), st.clone());
    // (To the end, even if the app goes away; what was staged goes after.)
    let saved = conflicts::detached(async move {
        let r = uploads::save(&state, user, &to, mode, new, replacing).await;
        drop(staged);
        r.map_err(precondition)
    })
    .await?;
    let node = saved.node;
    let mut resp = done(!saved.over);
    let h = resp.headers_mut();
    if let Ok(v) = HeaderValue::from_str(&format!("\"{}\"", vfs::version(&node))) {
        h.insert(HeaderName::from_static("oc-etag"), v.clone());
        h.insert(ETAG, v);
    }
    // (Only if it was: some storage keeps no dates of ours.)
    if mtime.is_some_and(|t| t.timestamp() == node.mtime.timestamp()) {
        h.insert("x-oc-mtime", HeaderValue::from_static("accepted"));
    }
    with_id(st, u, path, &mut resp).await;
    Ok(resp)
}

/// `MKCOL`: a new folder.
pub async fn mkcol(st: &AppState, u: &User, path: &str) -> ApiResult<Response> {
    let (m, rel) = mounts::resolve(st, u.id, path).await?;
    // (The root and mount points are there too.)
    if rel.is_empty() || is_there(st, &m, &rel).await? {
        return Ok(not_allowed());
    }
    vfs::check_parent(st, u.id, path).await?;
    let state = st.clone();
    conflicts::detached(async move { vfs::mkdir_if(&state, &m, &rel, false).await }).await?;
    let mut resp = done(true);
    with_id(st, u, path, &mut resp).await;
    Ok(resp)
}

/// `DELETE`: to the trash, where there is one.
pub async fn delete(
    st: &AppState,
    u: &User,
    path: &str,
    headers: &HeaderMap,
) -> ApiResult<Response> {
    let (m, rel) = mounts::resolve(st, u.id, path).await?;
    if rel.is_empty() {
        return Err(ApiError::Forbidden);
    }
    let node = vfs::stat(st, &m, &rel).await?;
    let when = Precondition::of(headers)?;
    let only = match when {
        // (A folder's ETag covers all below it, which can't be held still
        // while it goes.)
        Precondition::Version(_) if node.is_dir => {
            return Err(ApiError::PreconditionFailed(None));
        }
        Precondition::Version(v) => Some(v),
        when => {
            when.check(Some(&node))?;
            None
        }
    };
    vfs::ensure_writable(st, &m).await?;
    conflicts::check_not_busy_inside(st, u.id, path).await?;
    let (user, at, state) = (u.id, path.to_string(), st.clone());
    conflicts::detached(async move {
        vfs::delete_version(&state, user, &at, true, only.as_deref()).await
    })
    .await?;
    Ok(done(false))
}

/// `MOVE` and `COPY`, to `Destination`. What is there is replaced (it goes
/// to the trash) unless `Overwrite: F`.
pub async fn transfer(
    st: &AppState,
    u: &User,
    from: &str,
    headers: &HeaderMap,
    copy: bool,
) -> ApiResult<Response> {
    let to = destination(headers, u)?;
    if from.is_empty() || to.is_empty() || from == to {
        return Err(ApiError::Forbidden);
    }
    let mode = match headers.get("overwrite").map(HeaderValue::as_bytes) {
        Some(b"F" | b"f") => OnConflict::Fail,
        _ => OnConflict::Replace,
    };
    let (m, rel) = mounts::resolve(st, u.id, from).await?;
    let is_dir = rel.is_empty() || vfs::stat(st, &m, &rel).await?.is_dir;
    // (Deleted in the instant after this, it is made again, as in the web
    // app: the item is never left without a place.)
    vfs::check_parent(st, u.id, &to).await?;
    if is_dir {
        conflicts::check_not_busy_inside(st, u.id, from).await?;
    }
    let (user, from, at, state) = (u.id, from.to_string(), to.clone(), st.clone());
    let replaced = conflicts::detached(async move {
        let source = if copy {
            Source::Copy(&from)
        } else {
            Source::Move(&from)
        };
        // (Written beside the old item first if there is one.)
        let beside = std::sync::atomic::AtomicBool::new(false);
        conflicts::write_at(&state, user, &at, is_dir, mode, source, |place, _| {
            if place != at {
                beside.store(true, std::sync::atomic::Ordering::Relaxed);
            }
            let (st, from) = (&state, &from);
            async move {
                if copy {
                    vfs::copy_path(st, user, from, &place).await
                } else {
                    vfs::move_path(st, user, from, &place).await
                }
            }
        })
        .await
        .map_err(precondition)?;
        Ok(beside.into_inner())
    })
    .await?;
    let mut resp = done(!replaced);
    with_id(st, u, &to, &mut resp).await;
    Ok(resp)
}

/// The `Destination` header's path in the user's tree.
fn destination(headers: &HeaderMap, u: &User) -> ApiResult<String> {
    let uri: Uri = headers
        .get("destination")
        .and_then(|d| d.to_str().ok())
        .and_then(|d| d.parse().ok())
        .ok_or_else(|| bad("the Destination header is missing or invalid"))?;
    // (Its host is this one, by whatever name the app knows it.)
    match target(&uri, u) {
        Ok((_, path)) => Ok(path),
        Err(ApiError::NotFound) => Err(ApiError::Forbidden),
        Err(e) => Err(e),
    }
}

/// 201 for something new, 204 otherwise.
fn done(created: bool) -> Response {
    if created {
        StatusCode::CREATED.into_response()
    } else {
        StatusCode::NO_CONTENT.into_response()
    }
}

/// A name already taken, for a client that asked for it not to be.
fn precondition(e: ApiError) -> ApiError {
    match e {
        ApiError::Exists(_) => ApiError::PreconditionFailed(None),
        e => e,
    }
}

async fn with_id(st: &AppState, u: &User, path: &str, resp: &mut Response) {
    let id = async {
        let (m, rel) = mounts::resolve(st, u.id, path).await?;
        id_of(st, &m, &rel).await
    };
    // (Done either way: the app finds the id in the next listing.)
    if let Ok(id) = id.await
        && let Ok(v) = HeaderValue::from_str(&format!("{id:08}{}", st.instance))
    {
        resp.headers_mut().insert("oc-fileid", v);
    }
}

async fn is_there(st: &AppState, m: &Mount, rel: &str) -> ApiResult<bool> {
    match vfs::stat(st, m, rel).await {
        Ok(_) => Ok(true),
        Err(ApiError::NotFound) => Ok(false),
        Err(e) => Err(e),
    }
}

fn flag(headers: &HeaderMap, name: &str) -> bool {
    headers
        .get(name)
        .is_some_and(|v| v == "1" || v.as_bytes().eq_ignore_ascii_case(b"true"))
}

/// The file's own date (`X-OC-MTime`: seconds since 1970, of which some
/// clients send a fraction; it is left out).
fn mtime(headers: &HeaderMap) -> Option<DateTime<Utc>> {
    let value = headers.get("x-oc-mtime")?.to_str().ok()?.trim();
    let (secs, part) = value.split_once('.').unwrap_or((value, "0"));
    let secs: i64 = secs.parse().ok()?;
    if !part.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    // (0 and before: the app doesn't know. After the year 9999: nonsense.)
    (1..253_402_300_800)
        .contains(&secs)
        .then(|| DateTime::from_timestamp(secs, 0))?
}

fn number(headers: &HeaderMap, name: &str) -> Option<i64> {
    headers.get(name)?.to_str().ok()?.trim().parse().ok()
}

/// What a request says must (not) be there.
enum Precondition {
    None,
    /// `If-None-Match: *`: nothing.
    New,
    /// `If-Match: *`: anything.
    There,
    /// `If-Match`: this version.
    Version(String),
}

impl Precondition {
    fn of(headers: &HeaderMap) -> ApiResult<Self> {
        let value = |name| match headers.get(name) {
            Some(v) => HeaderValue::to_str(v)
                .map(|v| Some(v.trim()))
                .map_err(|_| bad("invalid precondition header")),
            None => Ok(None),
        };
        match (value(IF_MATCH)?, value(IF_NONE_MATCH)?) {
            (None, None) => Ok(Self::None),
            (None, Some("*")) => Ok(Self::New),
            (Some("*"), None) => Ok(Self::There),
            (Some(v), None) => {
                // (A proxy may have weakened it: it names the same version.)
                let v = v.trim_start_matches("W/");
                v.strip_prefix('"')
                    .and_then(|v| v.strip_suffix('"'))
                    .filter(|v| !v.contains('"'))
                    .map(|v| Self::Version(v.into()))
                    .ok_or_else(|| bad("If-Match takes exactly one ETag"))
            }
            _ => Err(bad("use either If-Match: <etag> or If-None-Match: *")),
        }
    }

    fn check(&self, now: Option<&vfs::Node>) -> ApiResult<()> {
        let ok = match self {
            Self::None => true,
            Self::New => now.is_none(),
            Self::There => now.is_some(),
            Self::Version(v) => now.is_some_and(|n| vfs::check_version(n, Some(v)).is_ok()),
        };
        if ok {
            Ok(())
        } else {
            Err(ApiError::PreconditionFailed(None))
        }
    }
}

/// A staged file, removed when dropped.
pub struct Staged(std::path::PathBuf);

impl Drop for Staged {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

/// Take in a request's whole content for mount `m`: into its blobs, or a
/// staged file. An error unless it is all there and as the app says.
async fn receive(
    st: &AppState,
    m: &Mount,
    headers: &HeaderMap,
    body: Body,
) -> ApiResult<(Content, Option<Staged>)> {
    let mut check = Check::of(headers)?;
    let mut data = body.into_data_stream();
    if m.is_hashed() {
        // (What was seen of it, and whether to its end, comes back this way.)
        let (tx, mut rx) = tokio::sync::oneshot::channel();
        let input = async_stream::try_stream! {
            let mut end = Ok(());
            while let Some(b) = data.next().await {
                match b {
                    Ok(b) => {
                        check.push(&b);
                        yield b;
                    }
                    Err(e) => {
                        end = Err(e);
                        break;
                    }
                }
            }
            let _ = tx.send((check, end.is_ok()));
            end.map_err(std::io::Error::other)?;
        };
        let stored = vfs::store_stream(st, m, Box::pin(input)).await;
        match rx.try_recv() {
            Ok((_, false)) => return Err(broken_off()),
            Ok((check, true)) => check.finish()?,
            // (Storing it failed before its end.)
            Err(_) => {}
        }
        let s = stored?;
        return Ok((Content::Blobs(s.hashes, s.sizes), None));
    }
    let staged = Staged(st.staging.join(format!("dav-{}", random_token(16))));
    let mut f = tokio::fs::File::create(&staged.0).await.map_err(io_error)?;
    while let Some(b) = data.next().await {
        let b: Bytes = b.map_err(|_| broken_off())?;
        check.push(&b);
        f.write_all(&b).await.map_err(io_error)?;
    }
    f.flush().await.map_err(io_error)?;
    check.finish()?;
    Ok((Content::Files(vec![staged.0.clone()]), Some(staged)))
}

fn broken_off() -> ApiError {
    bad("the upload broke off; send it again")
}

/// What an upload's headers say it is.
struct Check {
    length: Option<u64>,
    seen: u64,
    checksum: Option<(Box<dyn sha2::digest::DynDigest + Send>, Vec<u8>)>,
}

impl Check {
    fn of(headers: &HeaderMap) -> ApiResult<Self> {
        let checksum = match headers.get("oc-checksum").map(|v| v.to_str()) {
            None => None,
            Some(v) => {
                let (kind, sum) = v
                    .ok()
                    .and_then(|v| v.trim().split_once(':'))
                    .ok_or_else(|| bad("invalid OC-Checksum"))?;
                let digest: Option<Box<dyn sha2::digest::DynDigest + Send>> =
                    match kind.to_ascii_uppercase().as_str() {
                        "MD5" => Some(Box::<md5::Md5>::default()),
                        "SHA1" => Some(Box::<sha1::Sha1>::default()),
                        "SHA256" => Some(Box::<sha2::Sha256>::default()),
                        // (One we don't know can't be checked.)
                        _ => None,
                    };
                match digest {
                    Some(d) => Some((d, hex::decode(sum).map_err(|_| bad("invalid OC-Checksum"))?)),
                    None => None,
                }
            }
        };
        Ok(Self {
            length: number(headers, CONTENT_LENGTH.as_str()).and_then(|n| n.try_into().ok()),
            seen: 0,
            checksum,
        })
    }

    fn push(&mut self, b: &[u8]) {
        self.seen += b.len() as u64;
        if let Some((d, _)) = &mut self.checksum {
            d.update(b);
        }
    }

    fn finish(self) -> ApiResult<()> {
        if self.length.is_some_and(|n| n != self.seen) {
            return Err(broken_off());
        }
        if let Some((d, sum)) = self.checksum
            && d.finalize()[..] != sum[..]
        {
            return Err(bad(
                "the content does not match its checksum; send it again",
            ));
        }
        Ok(())
    }
}
