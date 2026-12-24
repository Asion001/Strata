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
use futures::{Stream, StreamExt};
use strata_storage::paths;
use tokio::io::AsyncWriteExt;

use super::dav::{id_of, not_allowed, target};
use super::parts::Room;
use crate::auth::{User, random_token};
use crate::conflicts::{self, OnConflict, Source};
use crate::error::{ApiError, ApiResult, bad, conflict, io_error};
use crate::mounts::{self, Mount};
use crate::state::AppState;
use crate::uploads::{self, Arrival, Content};
use crate::vfs::{self, Expect};

/// Where an upload goes, and what its headers say about it.
pub(super) struct Place {
    pub m: Mount,
    when: Precondition,
    make_parent: bool,
    mtime: Option<DateTime<Utc>>,
}

/// Check that a file with `headers` can be saved at `path`, before its
/// content is taken in. `None`: never there (the root, a mount point).
pub(super) async fn prepare(
    st: &AppState,
    u: &User,
    path: &str,
    headers: &HeaderMap,
) -> ApiResult<Option<Place>> {
    let (m, rel) = mounts::resolve(st, u.id, path).await?;
    if rel.is_empty() {
        return Ok(None);
    }
    let mut when = Precondition::of(headers, u, path)?;
    if !overwrites(headers) {
        if !matches!(when, Precondition::None | Precondition::New) {
            return Err(bad("Overwrite: F leaves no version to go over"));
        }
        when = Precondition::New;
    }
    vfs::ensure_writable(st, &m).await?;
    let make_parent = flag(headers, "x-nc-webdav-auto-mkcol");
    if !make_parent {
        vfs::check_parent(st, u.id, path).await?;
    }
    match vfs::stat(st, &m, &rel).await {
        Ok(n) if n.is_dir => return Err(conflict("a folder with that name already exists")),
        Ok(n) => when.check(Some(&n))?,
        Err(ApiError::NotFound) => when.check(None)?,
        Err(e) => return Err(e),
    }
    Ok(Some(Place {
        m,
        when,
        make_parent,
        mtime: mtime(headers),
    }))
}

/// Whether a request saves its file whatever is there.
pub(super) fn unconditional(headers: &HeaderMap) -> bool {
    overwrites(headers)
        && ![IF, IF_MATCH, IF_NONE_MATCH]
            .iter()
            .any(|h| headers.contains_key(h))
}

/// Save what was received as the file at `path`. To its end even if the app
/// goes away; what was `staged` goes after.
pub(super) async fn finish<T: Send + 'static>(
    st: &AppState,
    u: &User,
    path: &str,
    place: Place,
    content: Content,
    staged: T,
) -> ApiResult<Response> {
    let Place {
        m,
        when,
        make_parent,
        mtime,
    } = place;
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
    let saved = conflicts::detached(async move {
        let r = uploads::save(&state, user, &to, mode, new, replacing).await;
        drop(staged);
        r.map_err(precondition)
    })
    .await?;
    Ok(answer(st, u, path, &saved.node, !saved.over, mtime).await)
}

/// What the app is told of the file it saved.
pub(super) async fn answer(
    st: &AppState,
    u: &User,
    path: &str,
    node: &vfs::Node,
    created: bool,
    mtime: Option<DateTime<Utc>>,
) -> Response {
    let mut resp = done(created);
    let h = resp.headers_mut();
    if let Ok(v) = HeaderValue::from_str(&format!("\"{}\"", vfs::version(node))) {
        h.insert(HeaderName::from_static("oc-etag"), v.clone());
        h.insert(ETAG, v);
    }
    // (Only if it was: some storage keeps no dates of ours.)
    if mtime.is_some_and(|t| t.timestamp() == node.mtime.timestamp()) {
        h.insert("x-oc-mtime", HeaderValue::from_static("accepted"));
    }
    with_id(st, u, path, &mut resp).await;
    resp
}

/// `PUT`: a whole file, new or over the one that is there.
pub async fn put(
    st: &AppState,
    u: &User,
    path: &str,
    headers: &HeaderMap,
    body: Body,
) -> ApiResult<Response> {
    // (A part would replace the whole.)
    if headers.contains_key(CONTENT_RANGE) {
        return Err(bad(
            "a file is uploaded whole; Content-Range isn't supported",
        ));
    }
    let Some(place) = prepare(st, u, path, headers).await? else {
        return Ok(not_allowed());
    };
    let check = Check::of(headers, CONTENT_LENGTH.as_str())?;
    let (content, staged) = receive(st, &place.m, check, body.into_data_stream(), |_| {
        broken_off()
    })
    .await?;
    finish(st, u, path, place, content, staged).await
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
    let when = Precondition::of(headers, u, path)?;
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
    let mode = if overwrites(headers) {
        OnConflict::Replace
    } else {
        OnConflict::Fail
    };
    let (m, rel) = mounts::resolve(st, u.id, from).await?;
    let is_dir = rel.is_empty() || vfs::stat(st, &m, &rel).await?.is_dir;
    // Of a folder, the folder alone if asked so.
    let alone = copy && is_dir && headers.get("depth").is_some_and(|d| d == "0");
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
                if alone {
                    let (m, rel) = mounts::resolve(st, user, &place).await?;
                    vfs::ensure_writable(st, &m).await?;
                    if rel.is_empty() || is_there(st, &m, &rel).await? {
                        return Err(conflict("destination already exists"));
                    }
                    vfs::mkdir_if(st, &m, &rel, false).await.map(drop)
                } else if copy {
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
pub(super) fn destination(headers: &HeaderMap, u: &User) -> ApiResult<String> {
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

/// Not told to leave what is there (`Overwrite: F`).
fn overwrites(headers: &HeaderMap) -> bool {
    !headers
        .get("overwrite")
        .is_some_and(|v| v.as_bytes().eq_ignore_ascii_case(b"F"))
}

fn flag(headers: &HeaderMap, name: &str) -> bool {
    headers
        .get(name)
        .is_some_and(|v| v == "1" || v.as_bytes().eq_ignore_ascii_case(b"true"))
}

/// The file's own date (`X-OC-MTime`: seconds since 1970, of which some
/// clients send a fraction; it is left out).
pub(super) fn mtime(headers: &HeaderMap) -> Option<DateTime<Utc>> {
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

const IF: HeaderName = HeaderName::from_static("if");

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
    /// What `headers` ask of the file at `path`.
    fn of(headers: &HeaderMap, u: &User, path: &str) -> ApiResult<Self> {
        let value = |name| match headers.get(name) {
            Some(v) => HeaderValue::to_str(v)
                .map(|v| Some(v.trim()))
                .map_err(|_| bad("invalid precondition header")),
            None => Ok(None),
        };
        // (Any other `If`, say with a lock, asks for what is never so here.)
        if let Some(v) = value(IF)? {
            if headers.contains_key(IF_MATCH) || headers.contains_key(IF_NONE_MATCH) {
                return Err(bad("use only one of If, If-Match and If-None-Match"));
            }
            return if_header(v, headers, u, path)
                .map(Self::Version)
                .ok_or(ApiError::PreconditionFailed(None));
        }
        match (value(IF_MATCH)?, value(IF_NONE_MATCH)?) {
            (None, None) => Ok(Self::None),
            (None, Some("*")) => Ok(Self::New),
            (Some("*"), None) => Ok(Self::There),
            (Some(v), None) => one_etag(v)
                .map(Self::Version)
                .ok_or_else(|| bad("If-Match takes exactly one ETag")),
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

fn one_etag(v: &str) -> Option<String> {
    // (A proxy may have weakened it: it names the same version.)
    v.trim_start_matches("W/")
        .strip_prefix('"')?
        .strip_suffix('"')
        .filter(|v| !v.contains('"'))
        .map(Into::into)
}

/// The version WebDAV's `If: <address> (["etag"])` asks for at `path`: how
/// an app says it of the `Destination`. Without an address it is about the
/// request's own.
fn if_header(v: &str, headers: &HeaderMap, u: &User, path: &str) -> Option<String> {
    let list = match v.strip_prefix('<') {
        Some(v) => {
            let (at, list) = v.split_once('>')?;
            let (_, at) = target(&at.parse().ok()?, u).ok()?;
            (at == path).then_some(list)?
        }
        None if headers.contains_key("destination") => return None,
        None => v,
    };
    let tag = list.trim().strip_prefix('(')?.strip_suffix(')')?;
    one_etag(tag.trim().strip_prefix('[')?.strip_suffix(']')?.trim())
}

/// A staged file, removed when dropped.
pub(super) struct Staged(pub std::path::PathBuf);

impl Drop for Staged {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

/// Take in a request's whole content for mount `m`: into its blobs, or a
/// staged file. An error unless it is all there and as the app says; `lost`
/// says what it is if `data` fails.
pub(super) async fn receive<E>(
    st: &AppState,
    m: &Mount,
    mut check: Check,
    mut data: impl Stream<Item = Result<Bytes, E>> + Send + Unpin + 'static,
    lost: fn(E) -> ApiError,
) -> ApiResult<(Content, Option<Staged>)>
where
    E: Send + 'static,
{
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
                        end = Err(lost(e));
                        break;
                    }
                }
            }
            let whole = end.is_ok();
            let _ = tx.send(end.map(|()| check));
            if !whole {
                Err(std::io::Error::other("the upload broke off"))?;
            }
        };
        let stored = vfs::store_stream(st, m, Box::pin(input)).await;
        // (Nothing came if storing it failed before its end.)
        if let Ok(end) = rx.try_recv() {
            end?.finish()?;
        }
        let s = stored?;
        return Ok((Content::Blobs(s.hashes, s.sizes), None));
    }
    let staged = Staged(st.staging.join(format!("dav-{}", random_token(16))));
    to_file(&staged, check, data, None).await?;
    Ok((Content::Files(vec![staged.0.clone()]), Some(staged)))
}

const IDLE: std::time::Duration = std::time::Duration::from_secs(120);

/// Write a request's whole content to a staged file. An error unless it is
/// all there and as the app says. `room` is asked now and then, and at the
/// end, whether what is written by then may stay.
pub(super) async fn to_file<E>(
    to: &Staged,
    mut check: Check,
    mut data: impl Stream<Item = Result<Bytes, E>> + Unpin,
    room: Option<&Room<'_>>,
) -> ApiResult<()> {
    const STEP: u64 = 8 << 20;
    let mut next = STEP;
    let mut f = tokio::fs::File::create(&to.0).await.map_err(io_error)?;
    // (A phone that lost its network says nothing more, not even that.)
    while let Some(b) = tokio::time::timeout(IDLE, data.next())
        .await
        .map_err(|_| broken_off())?
    {
        let b: Bytes = b.map_err(|_| broken_off())?;
        check.push(&b);
        f.write_all(&b).await.map_err(io_error)?;
        if check.seen >= next {
            next = check.seen + STEP;
            if let Some(r) = room {
                r.check(0).await?;
            }
        }
    }
    f.flush().await.map_err(io_error)?;
    check.finish()?;
    match room {
        Some(r) => {
            // (It waits for the others, over a power cut too.)
            f.sync_all().await.map_err(io_error)?;
            r.check(0).await
        }
        None => Ok(()),
    }
}

fn broken_off() -> ApiError {
    bad("the upload broke off; send it again")
}

/// What an upload's headers say it is.
pub(super) struct Check {
    pub length: Option<u64>,
    seen: u64,
    pub checksum: Option<(Box<dyn sha2::digest::DynDigest + Send>, Vec<u8>)>,
}

impl Check {
    /// With its size in the header `length`.
    pub fn of(headers: &HeaderMap, length: &str) -> ApiResult<Self> {
        let length = match headers.get(length) {
            None => None,
            Some(v) => {
                let n = v.to_str().ok().and_then(|v| v.trim().parse().ok());
                Some(n.ok_or_else(|| bad(format!("invalid {length}")))?)
            }
        };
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
            length,
            seen: 0,
            checksum,
        })
    }

    pub fn push(&mut self, b: &[u8]) {
        self.seen += b.len() as u64;
        if let Some((d, _)) = &mut self.checksum {
            d.update(b);
        }
    }

    pub fn finish(self) -> ApiResult<()> {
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
