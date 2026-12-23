//! Uploading a file in parts (Nextcloud's chunked upload, version 2): large
//! files, and what the apps upload by themselves.
//!
//! `MKCOL /remote.php/dav/uploads/<user>/<name>` starts one, `PUT …/<number>`
//! sends a part, `MOVE …/.file` makes them, in the order of their numbers,
//! the file at `Destination`. `PROPFIND` says which parts are here.
//!
//! The parts wait on this server's disk (not on the storage the file goes
//! to), each written under another name first. None is put in its place while
//! they are put together. An upload nothing is
//! sent for in 2 days is dropped (`expire`).

use std::path::PathBuf;

use axum::body::Body;
use axum::http::header::{CONTENT_LENGTH, HeaderMap, HeaderName, HeaderValue};
use axum::http::{Method, StatusCode};
use axum::response::{IntoResponse, Response};
use chrono::{DateTime, Utc};
use futures::StreamExt;
use percent_encoding::percent_decode_str;
use serde::{Deserialize, Serialize};
use strata_nc_compat::dav::{self, DAV, Prop, Value};

use super::dav::{asked, not_allowed, options, xml};
use super::write::{self, Check, Staged};
use crate::auth::{User, random_token};
use crate::conflicts::{self, claim_key, wait_claim};
use crate::error::{ApiError, ApiResult, bad, io_error};
use crate::mounts;
use crate::state::AppState;
use crate::uploads::{self, Content};
use crate::vfs;

/// A request below `/remote.php/dav/uploads/` (`rest`).
pub async fn answer(
    st: &AppState,
    u: &User,
    method: &Method,
    rest: &str,
    headers: &HeaderMap,
    body: Body,
) -> ApiResult<Response> {
    let rest = percent_decode_str(rest.trim_end_matches('/'))
        .decode_utf8()
        .map_err(|_| bad("the path is not UTF-8"))?;
    let mut rest = rest.split('/');
    // (Their own only, as with files.)
    if rest.next() != Some(&u.username) {
        return Err(ApiError::NotFound);
    }
    let (name, part) = match (rest.next(), rest.next(), rest.next()) {
        (Some(name), part, None) if !name.is_empty() => (name, part),
        _ => return Err(ApiError::NotFound),
    };
    if name.len() > 255 || name.contains(char::is_control) {
        return Err(bad("invalid upload name"));
    }
    match (method.as_str(), part) {
        ("OPTIONS", _) => Ok(options()),
        ("MKCOL", None) => start(st, u, name, headers).await,
        ("PROPFIND", None) => list(st, u, name, headers, body).await,
        ("DELETE", None) => cancel(st, u, name).await,
        ("PUT", Some(n)) => put(st, u, name, n, headers, body).await,
        ("MOVE", Some(".file")) => {
            // (To the end, even if the app stops waiting: it asks again, and
            // gets the answer then.)
            let (st, u, name) = (st.clone(), u.clone(), name.to_string());
            let headers = headers.clone();
            conflicts::detached(async move { assemble(&st, &u, &name, &headers).await }).await
        }
        _ => Ok(not_allowed()),
    }
}

/// What the app was told once the parts were a file, to be told again.
#[derive(Clone, Serialize, Deserialize)]
struct Told {
    status: u16,
    headers: Vec<(String, String)>,
}

const TOLD: [&str; 4] = ["etag", "oc-etag", "oc-fileid", "x-oc-mtime"];

impl Told {
    fn of(r: &Response) -> Self {
        let value = |n: &str| Some((n.to_string(), r.headers().get(n)?.to_str().ok()?.into()));
        Self {
            status: r.status().as_u16(),
            headers: TOLD.into_iter().filter_map(value).collect(),
        }
    }

    fn again(self) -> Response {
        let status = StatusCode::from_u16(self.status).unwrap_or(StatusCode::CREATED);
        let mut r = status.into_response();
        for (n, v) in self.headers {
            if let (Ok(n), Ok(v)) = (HeaderName::try_from(n), HeaderValue::try_from(v)) {
                r.headers_mut().insert(n, v);
            }
        }
        r
    }
}

#[derive(sqlx::FromRow)]
struct Row {
    token: String,
    total: Option<i64>,
    destination: Option<String>,
    answer: Option<sqlx::types::Json<Told>>,
}

async fn load(st: &AppState, u: &User, name: &str) -> ApiResult<Row> {
    sqlx::query_as(
        "SELECT token, total, destination, answer FROM dav_uploads
         WHERE user_id = $1 AND name = $2",
    )
    .bind(u.id)
    .bind(name)
    .fetch_optional(&st.db)
    .await?
    .ok_or(ApiError::NotFound)
}

/// One that isn't a file yet.
async fn load_open(st: &AppState, u: &User, name: &str) -> ApiResult<String> {
    let row = load(st, u, name).await?;
    match row.answer {
        None => Ok(row.token),
        Some(_) => Err(ApiError::NotFound),
    }
}

fn root(st: &AppState) -> PathBuf {
    st.cfg.data_dir.join("parts")
}

fn whole_key(u: &User, name: &str) -> String {
    format!("parts:{}/{name}", u.id)
}

fn part_key(token: &str) -> String {
    format!("part:{token}/")
}

/// `MKCOL`: start an upload.
async fn start(st: &AppState, u: &User, name: &str, headers: &HeaderMap) -> ApiResult<Response> {
    // Refused before anything is sent, where that is known.
    if headers.contains_key("destination") {
        let to = write::destination(headers, u)?;
        let (m, rel) = mounts::resolve(st, u.id, &to).await?;
        if rel.is_empty() {
            return Err(ApiError::Forbidden);
        }
        vfs::ensure_writable(st, &m).await?;
    }
    // (The name of one that became a file is free again.)
    let started = sqlx::query(
        "INSERT INTO dav_uploads (user_id, name, token) VALUES ($1, $2, $3)
         ON CONFLICT (user_id, name) DO UPDATE
           SET token = EXCLUDED.token, total = NULL, destination = NULL,
               answer = NULL, touched_at = now()
           WHERE dav_uploads.answer IS NOT NULL",
    )
    .bind(u.id)
    .bind(name)
    .bind(random_token(16))
    .execute(&st.db)
    .await?;
    if started.rows_affected() == 0 {
        return Ok(not_allowed()); // there already: go on with it
    }
    Ok(StatusCode::CREATED.into_response())
}

/// A part that is here.
struct Part {
    number: u32,
    name: String,
    size: u64,
    at: DateTime<Utc>,
}

/// A part's number, up to 99999. (Some apps fill it up with zeros.)
fn number_of(name: &str) -> Option<u32> {
    let digits = (1..=20).contains(&name.len()) && name.bytes().all(|b| b.is_ascii_digit());
    let n = digits.then(|| name.parse().ok())?;
    n.filter(|n| *n < 100_000)
}

fn cap(st: &AppState) -> u64 {
    st.cfg.upload_parts_mb.saturating_mul(1 << 20)
}

/// What a part counts for at least: many small files fill a disk too.
const LEAST: u64 = 64 << 10;

/// What a user's unfinished uploads may take, also what is being received
/// now.
pub(super) struct Room<'a> {
    st: &'a AppState,
    user: i64,
    /// The upload it is asked for.
    token: String,
    /// A part that is being replaced: not counted.
    but: PathBuf,
}

impl Room<'_> {
    /// Refuse if it is exceeded, with `more` to come, or the upload is over.
    pub async fn check(&self, more: u64) -> ApiResult<()> {
        let tokens: Vec<String> = sqlx::query_scalar(
            "SELECT token FROM dav_uploads WHERE user_id = $1 AND answer IS NULL",
        )
        .bind(self.user)
        .fetch_all(&self.st.db)
        .await?;
        if !tokens.contains(&self.token) {
            return Err(ApiError::NotFound);
        }
        let (root, but) = (root(self.st), self.but.clone());
        let used = tokio::task::spawn_blocking(move || {
            let files = tokens
                .iter()
                .filter_map(|t| std::fs::read_dir(root.join(t)).ok())
                .flatten()
                .flatten();
            // (One gone meanwhile takes nothing.)
            files
                .filter(|f| f.path() != but)
                .filter_map(|f| Some(f.metadata().ok()?.len().max(LEAST)))
                .sum::<u64>()
        })
        .await
        .map_err(|e| ApiError::Internal(e.into()))?;
        if used.saturating_add(more) > cap(self.st) {
            return Err(ApiError::NoSpace(
                "too much is waiting in unfinished uploads; finish or cancel some first",
            ));
        }
        Ok(())
    }
}

/// Note that an upload is in use, so that it isn't dropped as forgotten.
/// `false`: it is over, or cancelled.
async fn touch(st: &AppState, token: &str) -> ApiResult<bool> {
    let r = sqlx::query(
        "UPDATE dav_uploads SET touched_at = now() WHERE token = $1 AND answer IS NULL",
    )
    .bind(token)
    .execute(&st.db)
    .await?;
    Ok(r.rows_affected() > 0)
}

/// The parts of an upload, in order.
async fn parts(dir: PathBuf) -> ApiResult<Vec<Part>> {
    tokio::task::spawn_blocking(move || {
        let mut l = Vec::new();
        let files = match std::fs::read_dir(&dir) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(l),
            r => r?,
        };
        for f in files {
            let f = f?;
            let name = f.file_name().to_string_lossy().into_owned();
            // (Not one still being written.)
            if let Some(number) = number_of(&name) {
                let md = f.metadata()?;
                l.push(Part {
                    number,
                    name,
                    size: md.len(),
                    at: md.modified()?.into(),
                });
            }
        }
        l.sort_by(|a, b| (a.number, &a.name).cmp(&(b.number, &b.name)));
        Ok(l)
    })
    .await
    .map_err(|e| ApiError::Internal(e.into()))?
    .map_err(io_error)
}

/// `PUT`: one part, new or again.
async fn put(
    st: &AppState,
    u: &User,
    name: &str,
    part: &str,
    headers: &HeaderMap,
    body: Body,
) -> ApiResult<Response> {
    if number_of(part).is_none() {
        return Err(bad("a part is named by its number"));
    }
    let token = load_open(st, u, name).await?;
    // (Lets a `MOVE` that comes too early know.)
    let _writing = claim_key(st, format!("{}{}", part_key(&token), random_token(8)));
    if !touch(st, &token).await? {
        return Err(ApiError::NotFound);
    }
    let dir = root(st).join(&token);
    let written = write_part(st, u, name, &dir, part, headers, body).await;
    // Cancelled meanwhile: nothing of it stays.
    if !touch(st, &token).await? {
        let _ = tokio::fs::remove_dir_all(&dir).await;
        return Err(ApiError::NotFound);
    }
    written?;
    Ok(StatusCode::CREATED.into_response())
}

async fn write_part(
    st: &AppState,
    u: &User,
    name: &str,
    dir: &std::path::Path,
    part: &str,
    headers: &HeaderMap,
    body: Body,
) -> ApiResult<()> {
    let check = Check::of(headers, CONTENT_LENGTH.as_str())?;
    let token = dir.file_name().unwrap_or_default().to_string_lossy();
    let total = Check::of(headers, "oc-total-length")?.length;
    // (Rather than once the disk is full of it.)
    if total.is_some_and(|n| n > cap(st)) {
        return Err(ApiError::NoSpace("the file is too large to upload"));
    }
    if let Some(n) = total.and_then(|n| i64::try_from(n).ok()) {
        sqlx::query("UPDATE dav_uploads SET total = $2 WHERE token = $1")
            .bind(&*token)
            .bind(n)
            .execute(&st.db)
            .await?;
    }
    let to = dir.join(part);
    let room = Room {
        st,
        user: u.id,
        token: token.into_owned(),
        but: to.clone(),
    };
    room.check(check.length.unwrap_or(0)).await?;
    tokio::fs::create_dir_all(dir).await.map_err(io_error)?;
    let staged = Staged(dir.join(format!(".{part}.{}", random_token(8))));
    write::to_file(&staged, check, body.into_data_stream(), Some(&room)).await?;
    // (In one go: not after this request is gone.)
    let _one = one_at_a_time(st, u, name).await?;
    std::fs::rename(&staged.0, &to).map_err(io_error)?;
    let dir = tokio::fs::File::open(dir).await.map_err(io_error)?;
    dir.sync_all().await.map_err(io_error)
}

/// `PROPFIND`: which parts are here, for an app that goes on with it.
async fn list(
    st: &AppState,
    u: &User,
    name: &str,
    headers: &HeaderMap,
    body: Body,
) -> ApiResult<Response> {
    let (ask, children) = asked(headers, body).await?;
    let token = load_open(st, u, name).await?;
    let parts = parts(root(st).join(token)).await?;
    let mut base = "/remote.php/dav/uploads/".to_string();
    dav::encode_path_into(&mut base, &format!("{}/{name}/", u.username));
    let at = parts.iter().map(|p| p.at).max().unwrap_or_else(Utc::now);
    let mut out = dav::start();
    let folder: [Prop; 3] = [
        (DAV, "displayname", name.into()),
        (DAV, "resourcetype", Value::Collection),
        (DAV, "getlastmodified", dav::http_date(at).into()),
    ];
    dav::response(&mut out, &base, &ask, &folder);
    for p in parts.iter().filter(|_| children) {
        let part: [Prop; 5] = [
            (DAV, "displayname", p.name.as_str().into()),
            (DAV, "resourcetype", "".into()),
            (DAV, "getlastmodified", dav::http_date(p.at).into()),
            (DAV, "getcontentlength", (p.size as i64).into()),
            (DAV, "getcontenttype", "application/octet-stream".into()),
        ];
        dav::response(&mut out, &format!("{base}{}", p.name), &ask, &part);
    }
    out.push_str(dav::END);
    Ok(xml(StatusCode::MULTI_STATUS, out))
}

/// `DELETE`: the app gave up on it. (A part still being written goes when
/// its request ends.)
async fn cancel(st: &AppState, u: &User, name: &str) -> ApiResult<Response> {
    let _one = one_at_a_time(st, u, name).await?;
    let token: Option<String> = sqlx::query_scalar(
        "DELETE FROM dav_uploads WHERE user_id = $1 AND name = $2 RETURNING token",
    )
    .bind(u.id)
    .bind(name)
    .fetch_optional(&st.db)
    .await?;
    let token = token.ok_or(ApiError::NotFound)?;
    // (What stays, `expire` removes.)
    let _ = tokio::fs::remove_dir_all(root(st).join(token)).await;
    Ok(StatusCode::NO_CONTENT.into_response())
}

async fn one_at_a_time(st: &AppState, u: &User, name: &str) -> ApiResult<conflicts::Claim> {
    wait_claim(st, whole_key(u, name))
        .await
        .ok_or_else(|| ApiError::Unavailable("this upload is still being saved; try again".into()))
}

/// `MOVE`: put the parts together as the file at `Destination`. Asked again
/// (the answer was lost), it answers the same. If it fails, the parts stay.
async fn assemble(st: &AppState, u: &User, name: &str, headers: &HeaderMap) -> ApiResult<Response> {
    let to = write::destination(headers, u)?;
    let _one = one_at_a_time(st, u, name).await?;
    let row = load(st, u, name).await?;
    let same = row.destination.as_ref() == Some(&to);
    if let Some(told) = row.answer {
        return if same {
            Ok(told.0.again())
        } else {
            Err(ApiError::NotFound)
        };
    }
    if !touch(st, &row.token).await? {
        return Err(ApiError::NotFound);
    }
    let dir = root(st).join(&row.token);
    let parts = parts(dir.clone()).await?;
    if parts.windows(2).any(|w| w[0].number == w[1].number) {
        return Err(bad("two parts have the same number"));
    }
    let mut check = Check::of(headers, "oc-total-length")?;
    let total = row.total.and_then(|n| u64::try_from(n).ok());
    let size = parts.iter().map(|p| p.size).sum();
    let missing = match check.length.or(total) {
        Some(n) if n != size => Some(format!("the parts are {size} bytes together, not {n}")),
        Some(_) => None,
        // Not told: at least none is missing in between, or on its way.
        None if parts.windows(2).any(|w| w[1].number != w[0].number + 1)
            || parts.first().is_none_or(|p| p.number > 1) =>
        {
            Some("a part is missing".into())
        }
        None if arriving(st, &row.token) => Some(String::new()),
        None => None,
    };
    if let Some(what) = missing {
        return Err(if arriving(st, &row.token) {
            ApiError::Unavailable("a part is still being written; try again".into())
        } else {
            bad(format!("{what}; send what is missing"))
        });
    }
    check.length = Some(size);
    let files: Vec<PathBuf> = parts.iter().map(|p| dir.join(&p.name)).collect();
    // Saved before, and this server stopped before it could note that?
    let ours = if same {
        saved_before(st, u, &to, headers, &files, size).await?
    } else {
        None
    };
    let resp = match ours {
        Some(r) => r,
        None => save(st, u, &row.token, &to, headers, check, files).await?,
    };
    // It is a file now, whatever fails from here.
    let told = Told::of(&resp);
    let record = || {
        sqlx::query(
            "UPDATE dav_uploads SET answer = $3, touched_at = now()
             WHERE user_id = $1 AND token = $2",
        )
        .bind(u.id)
        .bind(&row.token)
        .bind(sqlx::types::Json(&told))
        .execute(&st.db)
    };
    let recorded = match record().await {
        Ok(r) => Ok(r),
        Err(_) => record().await,
    };
    // (Asked again, it is seen that they are saved.)
    if let Err(e) = recorded {
        tracing::warn!("an upload in parts is saved, but not recorded: {e}");
        return Err(ApiError::Unavailable(
            "the file is saved, but not all is done; try again".into(),
        ));
    }
    let _ = tokio::fs::remove_dir_all(&dir).await;
    Ok(resp)
}

fn arriving(st: &AppState, token: &str) -> bool {
    let key = part_key(token);
    st.claims.iter().any(|c| c.key().starts_with(&key))
}

/// Save the parts in `files` at `to`.
async fn save(
    st: &AppState,
    u: &User,
    token: &str,
    to: &str,
    headers: &HeaderMap,
    mut check: Check,
    files: Vec<PathBuf>,
) -> ApiResult<Response> {
    let Some(place) = write::prepare(st, u, to, headers).await? else {
        return Err(ApiError::Forbidden);
    };
    let mut data = uploads::one_after_another(&files);
    let (content, staged) = if place.m.is_hashed() {
        write::receive(st, &place.m, check, data, io_error).await?
    } else {
        // (Straight from the parts, read first only to check them.)
        if check.checksum.is_some() {
            while let Some(b) = data.next().await {
                check.push(&b.map_err(io_error)?);
            }
            check.finish()?;
        }
        (Content::Files(files), None)
    };
    sqlx::query("UPDATE dav_uploads SET destination = $2 WHERE token = $1")
        .bind(token)
        .bind(to)
        .execute(&st.db)
        .await?;
    write::finish(st, u, to, place, content, staged).await
}

/// The answer for the file at `path`, if it is what the parts in `files` are
/// together: it was saved, if not all that comes after.
async fn saved_before(
    st: &AppState,
    u: &User,
    path: &str,
    headers: &HeaderMap,
    files: &[PathBuf],
    size: u64,
) -> ApiResult<Option<Response>> {
    let (m, rel) = mounts::resolve(st, u.id, path).await?;
    let node = match vfs::stat(st, &m, &rel).await {
        Ok(n) if !n.is_dir && u64::try_from(n.size) == Ok(size) => n,
        Ok(_) | Err(ApiError::NotFound) => return Ok(None),
        Err(e) => return Err(e),
    };
    let ours = digest(uploads::one_after_another(files)).await?;
    let there = async { digest(vfs::read_stream(st, &m, &rel, &node, 0, size).await?).await };
    match there.await {
        Ok(d) if d == ours => {}
        Ok(_) => return Ok(None),
        // (Damaged, say: not to be kept from being replaced. With a
        // condition, what was saved could look like someone else's.)
        Err(e) if write::unconditional(headers) => {
            tracing::warn!("can't read what an upload in parts goes over: {e:?}");
            return Ok(None);
        }
        Err(e) => return Err(e),
    }
    let mtime = write::mtime(headers);
    // (Hashed, its date is saved with it: with another it is an older file.)
    if m.is_hashed() && mtime.is_some_and(|t| t.timestamp() != node.mtime.timestamp()) {
        return Ok(None);
    }
    let node = vfs::note_written(st, &m, &rel, node, mtime).await?;
    Ok(Some(write::answer(st, u, path, &node, true, mtime).await))
}

async fn digest(mut data: vfs::ByteStream) -> ApiResult<blake3::Hash> {
    let mut h = blake3::Hasher::new();
    while let Some(b) = data.next().await {
        h.update(&b.map_err(io_error)?);
    }
    Ok(h.finalize())
}

/// Drop uploads nothing was sent for in 2 days, and parts of none.
pub async fn expire(st: &AppState) -> anyhow::Result<()> {
    sqlx::query("DELETE FROM dav_uploads WHERE touched_at < now() - interval '2 days'")
        .execute(&st.db)
        .await?;
    let Ok(mut dirs) = tokio::fs::read_dir(root(st)).await else {
        return Ok(()); // none yet
    };
    while let Some(d) = dirs.next_entry().await? {
        // (A folder is only made for an upload that is recorded.)
        let token = d.file_name().to_string_lossy().into_owned();
        let known: bool =
            sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM dav_uploads WHERE token = $1)")
                .bind(&token)
                .fetch_one(&st.db)
                .await?;
        if !known {
            let _ = tokio::fs::remove_dir_all(d.path()).await;
        }
    }
    Ok(())
}
