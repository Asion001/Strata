//! WebDAV over the user's tree: browsing and downloading (changes are in
//! `write`).
//!
//! * **File ids** are `nodes.id`, which stays with a file when it is renamed,
//!   moved in its volume or saved. Mount points and the root have no row of
//!   their own: their ids are in ranges above.
//! * **ETags** of files are their version, the same in listings, downloads
//!   and writes (the apps compare them). A folder's changes whenever
//!   anything below it does: it is made of the journal positions of every
//!   volume at or below it. That is coarser than needed (a change elsewhere
//!   in the volume counts too, and costs a listing), and never too fine.

use axum::body::Body;
use axum::extract::State;
use axum::http::header::{ALLOW, CONTENT_TYPE};
use axum::http::{HeaderMap, HeaderName, HeaderValue, Method, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use chrono::{DateTime, Utc};
use futures::StreamExt;
use percent_encoding::percent_decode_str;
use strata_nc_compat::dav::{
    self, DAV, NC, OC, Prop, PropFind, Value, encode_path_into, error, http_date,
};
use strata_nc_compat::search::Search;
use strata_storage::paths;

use super::{NcUser, challenge, parts, preview, search, trashbin, write};
use crate::auth::User;
use crate::conflicts;
use crate::error::{ApiError, ApiResult, bad};
use crate::favorites;
use crate::files;
use crate::journal::{self, Cursor};
use crate::mounts::{self, Mount};
use crate::safe;
use crate::state::AppState;
use crate::vfs;

const ALLOWED: &str =
    "OPTIONS, GET, HEAD, PROPFIND, PROPPATCH, REPORT, SEARCH, PUT, MKCOL, DELETE, MOVE, COPY";
/// A body is a list of properties, or a small query.
const MAX_XML: usize = 64 * 1024;
/// Items to a part of an answer.
pub(super) const PART: usize = 200;
pub(super) const MOUNT_IDS: i64 = 1_000_000_000_000;
const ROOT_IDS: i64 = 2_000_000_000_000;

/// Everything below `/remote.php/`.
pub async fn handle(
    State(st): State<AppState>,
    auth: Result<NcUser, ApiError>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: Body,
) -> Response {
    let r = match auth {
        Ok(NcUser(u, _)) => answer(&st, &u, &method, &uri, &headers, body).await,
        Err(e) => Err(e),
    };
    r.unwrap_or_else(failed)
}

fn failed(e: ApiError) -> Response {
    e.log_internal();
    let status = e.status();
    let kind = match status {
        StatusCode::NOT_FOUND => "NotFound",
        StatusCode::UNAUTHORIZED => "NotAuthenticated",
        StatusCode::FORBIDDEN => "Forbidden",
        StatusCode::CONFLICT => "Conflict",
        StatusCode::PRECONDITION_FAILED => "PreconditionFailed",
        StatusCode::SERVICE_UNAVAILABLE => "ServiceUnavailable",
        StatusCode::INSUFFICIENT_STORAGE => "InsufficientStorage",
        s if s.is_client_error() => "BadRequest",
        _ => "Exception",
    };
    let mut resp = xml(status, error(kind, &e.public_message()));
    if status == StatusCode::UNAUTHORIZED {
        challenge(&mut resp);
    }
    resp
}

pub(super) fn xml(status: StatusCode, body: impl Into<Body>) -> Response {
    let ct = HeaderValue::from_static("application/xml; charset=utf-8");
    (status, [(CONTENT_TYPE, ct)], body.into()).into_response()
}

/// Where a request's address points: the part before the path (as sent, for
/// the hrefs of the answer) and the path in the user's tree.
pub(super) fn target(uri: &Uri, u: &User) -> ApiResult<(String, String)> {
    target_path(uri.path(), u)
}

pub(super) fn target_path(path: &str, u: &User) -> ApiResult<(String, String)> {
    let (base, rest) = if let Some(rest) = path.strip_prefix("/remote.php/dav/files/") {
        let name = rest.split('/').next().unwrap_or("");
        // (Their own files only: whether anyone else exists isn't told.)
        if percent_decode_str(name).decode_utf8().ok().as_deref() != Some(&u.username) {
            return Err(ApiError::NotFound);
        }
        path.split_at(path.len() - rest.len() + name.len())
    } else if let Some(rest) = path.strip_prefix("/remote.php/webdav") {
        path.split_at(path.len() - rest.len())
    } else {
        return Err(ApiError::NotFound);
    };
    if !rest.is_empty() && !rest.starts_with('/') {
        return Err(ApiError::NotFound);
    }
    let rest = percent_decode_str(rest)
        .decode_utf8()
        .map_err(|_| bad("the path is not UTF-8"))?;
    Ok((base.to_string(), paths::normalize(&rest)?))
}

pub(super) fn options() -> Response {
    let dav = HeaderName::from_static("dav");
    (
        [
            (ALLOW, HeaderValue::from_static(ALLOWED)),
            (dav, HeaderValue::from_static("1")),
        ],
        (),
    )
        .into_response()
}

async fn answer(
    st: &AppState,
    u: &User,
    method: &Method,
    uri: &Uri,
    headers: &HeaderMap,
    body: Body,
) -> ApiResult<Response> {
    if let Some(rest) = uri.path().strip_prefix("/remote.php/dav/uploads/") {
        return parts::answer(st, u, method, rest, headers, body).await;
    }
    if let Some(rest) = uri.path().strip_prefix("/remote.php/dav/trashbin/") {
        return trashbin::answer(st, u, method, rest, headers, body).await;
    }
    if matches!(uri.path(), "/remote.php/dav" | "/remote.php/dav/") {
        return match method.as_str() {
            "OPTIONS" => Ok(options()),
            "SEARCH" => find(st, u, body).await,
            _ => Err(ApiError::NotFound),
        };
    }
    let (base, path) = target(uri, u)?;
    match method.as_str() {
        "OPTIONS" => Ok(options()),
        "GET" | "HEAD" => get(st, u, &path, method, headers).await,
        "PROPFIND" => propfind(st, u, &base, &path, headers, body).await,
        "PROPPATCH" => proppatch(st, u, &base, &path, body).await,
        "REPORT" => {
            let ask = strata_nc_compat::search::parse_favorites(&text(body).await?)
                .map_err(|_| bad("only the favorites are reported"))?;
            // (What is asked about must be there.)
            let (m, rel) = mounts::resolve(st, u.id, &path).await?;
            vfs::stat(st, &m, &rel).await?;
            found(st, u, base, &path, search::favorites(ask)).await
        }
        "PUT" => write::put(st, u, &path, headers, body).await,
        // (No kind of body means anything here.)
        "MKCOL"
            if !axum::body::to_bytes(body, 0)
                .await
                .is_ok_and(|b| b.is_empty()) =>
        {
            Ok(StatusCode::UNSUPPORTED_MEDIA_TYPE.into_response())
        }
        "MKCOL" => write::mkcol(st, u, &path).await,
        "DELETE" => write::delete(st, u, &path, headers).await,
        "MOVE" => write::transfer(st, u, &path, headers, false).await,
        "COPY" => write::transfer(st, u, &path, headers, true).await,
        _ => Ok(not_allowed()),
    }
}

pub(super) fn not_allowed() -> Response {
    let allow = [(ALLOW, HeaderValue::from_static(ALLOWED))];
    (StatusCode::METHOD_NOT_ALLOWED, allow).into_response()
}

async fn get(
    st: &AppState,
    u: &User,
    path: &str,
    method: &Method,
    headers: &HeaderMap,
) -> ApiResult<Response> {
    let (m, rel) = mounts::resolve(st, u.id, path).await?;
    let node = vfs::stat(st, &m, &rel).await?;
    if node.is_dir {
        // (The apps ask with a HEAD whether a folder is there.)
        return Ok(if method == Method::HEAD {
            StatusCode::OK.into_response()
        } else {
            not_allowed()
        });
    }
    let mut resp = files::serve(st, &m, &rel, &node, headers, safe::Purpose::Dav).await?;
    let h = resp.headers_mut();
    if let Some(etag) = h.get(axum::http::header::ETAG).cloned() {
        h.insert("oc-etag", etag);
    }
    if let Ok(v) = HeaderValue::from_str(&http_date(node.mtime)) {
        h.insert(axum::http::header::LAST_MODIFIED, v);
    }
    Ok(resp)
}

/// One file or folder of an answer.
struct Item {
    path: String,
    name: String,
    is_dir: bool,
    size: i64,
    mtime: DateTime<Utc>,
    etag: String,
    id: i64,
    favorite: bool,
    mounted: bool,
    /// Its storage takes changes.
    writable: bool,
}

/// What a PROPFIND asks for, and whether also of what is in the folder.
pub(super) async fn asked(headers: &HeaderMap, body: Body) -> ApiResult<(PropFind, bool)> {
    let children = match headers.get("depth").map(HeaderValue::as_bytes) {
        Some(b"0") => false,
        Some(b"1") | None => true,
        // A whole tree in one answer: allowed to be refused (RFC 4918).
        Some(_) => return Err(ApiError::Forbidden),
    };
    let ask = PropFind::parse(&text(body).await?)
        .map_err(|_| bad("the request is not a valid PROPFIND"))?;
    Ok((ask, children))
}

/// The body of a request that is XML.
pub(super) async fn text(body: Body) -> ApiResult<String> {
    let body = axum::body::to_bytes(body, MAX_XML)
        .await
        .map_err(|_| bad("the request is too large"))?;
    String::from_utf8(body.into()).map_err(|_| bad("the request is not UTF-8"))
}

/// `SEARCH`: files and folders by what they are.
async fn find(st: &AppState, u: &User, body: Body) -> ApiResult<Response> {
    let s = search::parse(body).await?;
    let scope = search::scope(u, &s.scope)?;
    let mut base = "/remote.php/dav/files/".to_string();
    encode_path_into(&mut base, &u.username);
    found(st, u, base, &scope, s).await
}

/// The answer to a search below `scope`.
async fn found(
    st: &AppState,
    u: &User,
    base: String,
    scope: &str,
    s: Search,
) -> ApiResult<Response> {
    let around = Around::of(st, u).await?;
    let l = search::run(st, u, scope, &s).await?;
    let answer = Answer {
        st: st.clone(),
        user: u.username.clone(),
        base,
        ask: s.select,
    };
    let part = move |l: Vec<search::Found>| {
        let mut out = String::new();
        for f in l {
            // (Not there: unmounted since.)
            let Some(m) = around.mounts.iter().find(|m| m.id == f.mount_id) else {
                continue;
            };
            let item = Item {
                etag: if f.is_dir {
                    folder_etag(&around.now, &around.mounts, m, &f.path)
                } else {
                    vfs::version_of(m.is_hashed(), f.size, f.etag.as_deref())
                },
                favorite: around.favorites.contains(&f.id),
                writable: around.writable.contains(&m.connection_id),
                id: f.id,
                path: f.path,
                name: f.name,
                is_dir: f.is_dir,
                size: f.size,
                mtime: f.mtime,
                mounted: f.mounted,
            };
            answer.add(&mut out, &item);
        }
        out
    };
    Ok(multistatus(
        futures::stream::iter([dav::start()])
            .chain(futures::stream::iter(l).chunks(PART).map(part)),
    ))
}

/// A 207 answer, a part at a time: a long listing's is large.
pub(super) fn multistatus(parts: impl futures::Stream<Item = String> + Send + 'static) -> Response {
    let parts = parts
        .chain(futures::stream::iter([dav::END.to_string()]))
        .map(Ok::<_, std::convert::Infallible>);
    xml(StatusCode::MULTI_STATUS, Body::from_stream(parts))
}

/// `PROPPATCH`: star an item, or date a file. All of it, or nothing.
async fn proppatch(
    st: &AppState,
    u: &User,
    base: &str,
    path: &str,
    body: Body,
) -> ApiResult<Response> {
    let changes = dav::parse_patch(&text(body).await?)
        .map_err(|_| bad("the request is not a valid PROPPATCH"))?;
    let (m, rel) = mounts::resolve(st, u.id, path).await?;
    let node = vfs::stat(st, &m, &rel).await?;
    let is_dir = node.is_dir;
    let (mut star, mut date) = (None, None);
    let mut can = Vec::new();
    for ((ns, name), value) in &changes {
        can.push(match (ns.as_str(), name.as_str(), value) {
            (OC, "favorite", v) if !path.is_empty() => {
                let v = v.as_deref().map(str::trim);
                star = Some(matches!(v, Some("1" | "true" | "yes")));
                true
            }
            (DAV, "lastmodified" | "getlastmodified", Some(v)) if !is_dir => {
                date = search::date(v.trim()).filter(|t| t.timestamp() > 0);
                date.is_some()
            }
            _ => false,
        });
    }
    let mut all = !can.contains(&false);
    if all {
        // (One put there outside Strata gets its row first.)
        id_of(st, &m, &rel).await?;
        if let Some(t) = date {
            let (st, m, rel) = (st.clone(), m.clone(), rel.clone());
            let set = conflicts::detached(async move {
                vfs::ensure_writable(&st, &m).await?;
                vfs::set_date(&st, &m, &rel, &node, t).await
            });
            match set.await {
                Ok(()) => {}
                // Not one this storage takes.
                Err(ApiError::Forbidden | ApiError::ReadOnly) => {
                    all = false;
                    for (((ns, _), _), can) in changes.iter().zip(&mut can) {
                        *can = ns != DAV;
                    }
                }
                Err(e) => return Err(e),
            }
        }
        if let (true, Some(on)) = (all, star) {
            favorites::set(st, u.id, &m, &rel, on).await?;
        }
    }
    let went: Vec<_> = changes
        .into_iter()
        .zip(can)
        .map(|((name, _), can)| {
            let status = match (all, can) {
                (true, _) => "200 OK",
                (_, true) => "424 Failed Dependency",
                _ => "403 Forbidden",
            };
            (name, status)
        })
        .collect();
    let href = href(base, path, is_dir);
    Ok(xml(StatusCode::MULTI_STATUS, dav::patched(&href, &went)))
}

fn href(base: &str, path: &str, is_dir: bool) -> String {
    let mut href = format!("{base}/");
    encode_path_into(&mut href, path);
    if is_dir && !href.ends_with('/') {
        href.push('/');
    }
    href
}

/// What the items of an answer are told by, besides themselves.
struct Around {
    /// (Read before the items: a change in between is then still ahead.)
    now: Cursor,
    mounts: std::sync::Arc<Vec<Mount>>,
    /// The connections that take changes.
    writable: std::collections::HashSet<i64>,
    /// Ids, as the apps know them.
    favorites: std::collections::HashSet<i64>,
}

impl Around {
    async fn of(st: &AppState, u: &User) -> ApiResult<Self> {
        let mounts = mounts::user_mounts(st, u.id).await?;
        let now = journal::current_cursor(st, u.id).await?;
        let writable = vfs::known_writable(st, mounts.iter().map(|x| x.connection_id)).await?;
        let favorites = favorites::of(st, u.id).await?.into_iter();
        Ok(Self {
            now,
            writable: writable.into_iter().collect(),
            favorites: favorites
                .filter_map(|(node, mount)| node.or(mount.map(|m| MOUNT_IDS + m)))
                .collect(),
            mounts,
        })
    }
}

async fn propfind(
    st: &AppState,
    u: &User,
    base: &str,
    path: &str,
    headers: &HeaderMap,
    body: Body,
) -> ApiResult<Response> {
    let (ask, children) = asked(headers, body).await?;
    let (m, rel) = mounts::resolve(st, u.id, path).await?;
    let node = vfs::stat(st, &m, &rel).await?;
    if node.is_dir && !m.is_hashed() {
        // Changes made outside Strata: looked for first, so that they show
        // in the folder's ETag (which a Depth 0 asks for, to compare).
        vfs::scan_now_if_stale(st, &m, &rel).await?;
    }
    let Around {
        now,
        mounts,
        writable,
        favorites,
    } = Around::of(st, u).await?;
    let mount_point = rel.is_empty();
    let id = match (mount_point, path.is_empty()) {
        (true, true) => ROOT_IDS + u.id,
        _ => id_of(st, &m, &rel).await?,
    };
    let this = Item {
        name: match paths::split(path) {
            Some((_, name)) => name.into(),
            None => u.username.clone(),
        },
        is_dir: node.is_dir,
        size: node.size,
        mtime: if mount_point {
            m.created_at
        } else {
            node.mtime
        },
        etag: if node.is_dir {
            folder_etag(&now, &mounts, &m, path)
        } else {
            vfs::version(&node)
        },
        favorite: favorites.contains(&id),
        id,
        mounted: mount_point && !path.is_empty(),
        writable: writable.contains(&m.connection_id),
        path: path.to_string(),
    };
    let (m, entries) = if node.is_dir && children {
        vfs::list(st, u.id, path).await?
    } else {
        (m, Vec::new())
    };
    // (The mounts in the list that take changes.)
    let takes: std::collections::HashSet<i64> = mounts
        .iter()
        .filter(|x| writable.contains(&x.connection_id))
        .map(|x| x.id)
        .collect();
    let answer = Answer {
        st: st.clone(),
        user: u.username.clone(),
        base: base.to_string(),
        ask,
    };
    let mut start = dav::start();
    answer.add(&mut start, &this);
    let rest = move |entries: Vec<vfs::Entry>| {
        let mut out = String::new();
        for e in entries {
            let path = paths::join(&this.path, &e.name);
            // (A mount in the list is the one at exactly that path.)
            let on = mounts.iter().find(|x| Some(x.id) == e.mount_id);
            let id = e.id.unwrap_or(MOUNT_IDS + e.mount_id.unwrap_or(0));
            let item = Item {
                etag: if e.is_dir {
                    folder_etag(&now, &mounts, on.unwrap_or(&m), &path)
                } else {
                    vfs::entry_version(&m, &e)
                },
                favorite: favorites.contains(&id),
                id,
                path,
                name: e.name,
                is_dir: e.is_dir,
                size: e.size,
                mtime: e.mtime,
                mounted: e.mount_id.is_some(),
                writable: match e.mount_id {
                    Some(id) => takes.contains(&id),
                    None => this.writable,
                },
            };
            answer.add(&mut out, &item);
        }
        out
    };
    Ok(multistatus(futures::stream::iter([start]).chain(
        futures::stream::iter(entries).chunks(PART).map(rest),
    )))
}

/// What every item of an answer needs.
struct Answer {
    st: AppState,
    user: String,
    base: String,
    ask: PropFind,
}

impl Answer {
    fn add(&self, out: &mut String, item: &Item) {
        let href = href(&self.base, &item.path, item.is_dir);
        dav::response(out, &href, &self.ask, &props(&self.st, &self.user, item));
    }
}

/// The id of a file or folder that is there. (One put there outside Strata
/// is found by looking at its folder, which tells everyone else of it too.)
pub(super) async fn id_of(st: &AppState, m: &Mount, rel: &str) -> ApiResult<i64> {
    if rel.is_empty() {
        return Ok(MOUNT_IDS + m.id);
    }
    if let Some(id) = vfs::node_id(st, m.volume_id, rel).await? {
        return Ok(id);
    }
    let parent = paths::split(rel).map_or("", |(p, _)| p);
    vfs::scan_dir(st, m, parent).await?;
    vfs::node_id(st, m.volume_id, rel)
        .await?
        .ok_or(ApiError::NotFound)
}

/// The ETag of the folder at `path`, which is on mount `m`.
fn folder_etag(now: &Cursor, mounts: &[Mount], m: &Mount, path: &str) -> String {
    let mut volumes = vec![m.volume_id];
    volumes.extend(
        mounts
            .iter()
            .filter(|x| paths::strip_prefix(&x.path, path).is_some())
            .map(|x| x.volume_id),
    );
    volumes.sort_unstable();
    volumes.dedup();
    let mut h = blake3::Hasher::new();
    // (The user's own journal has their mounts coming and going.)
    h.update(&now.u.to_le_bytes());
    for v in volumes {
        h.update(&v.to_le_bytes());
        // (Not there: mounted since; the next answer has it.)
        h.update(&now.v.get(&v).copied().unwrap_or(-1).to_le_bytes());
    }
    h.finalize().to_hex()[..32].to_string()
}

/// Everything an item has. (What isn't here is answered as missing.)
fn props(st: &AppState, user: &str, i: &Item) -> Vec<Prop> {
    let id = format!("{:08}{}", i.id, st.instance);
    let mut p: Vec<Prop> = vec![
        (DAV, "displayname", i.name.as_str().into()),
        (DAV, "getlastmodified", http_date(i.mtime).into()),
        (DAV, "getetag", format!("\"{}\"", i.etag).into()),
        (OC, "id", id.into()),
        (OC, "fileid", i.id.into()),
        (OC, "permissions", permissions(i).into()),
        (OC, "favorite", i64::from(i.favorite).into()),
        (OC, "comments-unread", 0.into()),
        (OC, "owner-id", user.into()),
        (OC, "owner-display-name", user.into()),
        (OC, "share-types", "".into()),
        (NC, "is-encrypted", 0.into()),
        (
            NC,
            "mount-type",
            if i.mounted { "external" } else { "" }.into(),
        ),
    ];
    if i.is_dir {
        p.extend([
            (DAV, "resourcetype", Value::Collection),
            // (Unlimited: nothing here has a quota.)
            (DAV, "quota-available-bytes", (-3).into()),
            (NC, "has-preview", "false".into()),
        ]);
    } else {
        let preview = preview::has_preview(&i.name, i.size);
        let kind = media_type(&i.name);
        if kind.starts_with("image/") || kind.starts_with("video/") {
            // (The best known: uploads keep the date the photo was taken.)
            let taken = i.mtime.timestamp().into();
            p.push((NC, "metadata-photos-original_date_time", taken));
        }
        p.extend([
            (DAV, "resourcetype", "".into()),
            (DAV, "getcontentlength", i.size.into()),
            (DAV, "getcontenttype", kind.into()),
            (OC, "size", i.size.into()),
            (NC, "has-preview", preview.to_string().into()),
        ]);
    }
    p
}

/// What may be done with an item, a letter each: G read, D delete, N rename,
/// V move, W write, C and K add files and folders, M mounted. (No R: there
/// is no sharing from the apps.)
fn permissions(i: &Item) -> &'static str {
    match (i.writable, i.is_dir, i.mounted) {
        (false, _, true) => "GM",
        (false, _, false) => "G",
        // (The mount itself is removed in the web app, not deleted.)
        (true, _, true) => "GMNVCK",
        (true, true, _) if i.path.is_empty() => "GCK",
        (true, true, _) => "GDNVCK",
        (true, false, _) => "GDNVW",
    }
}

pub(super) const RAW: [&str; 12] = [
    "arw", "cr2", "cr3", "dng", "nef", "nrw", "orf", "pef", "raf", "raw", "rw2", "srw",
];

/// A file's type by its name, for the apps to pick an icon and a viewer by
/// (what is served is decided from the content, see `safe`).
pub(super) fn media_type(name: &str) -> String {
    let ext = name.rsplit_once('.').map_or("", |(_, e)| e);
    if RAW.iter().any(|r| r.eq_ignore_ascii_case(ext)) {
        return "image/x-dcraw".into();
    }
    // (TypeScript, far more often than a recording: not for the media tab.)
    if ext.eq_ignore_ascii_case("ts") {
        return "text/plain".into();
    }
    mime_guess::from_path(name)
        .first_or_octet_stream()
        .essence_str()
        .into()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn media_types() {
        for (name, t) in [
            ("a.JPG", "image/jpeg"),
            ("a.heic", "image/heic"),
            ("a.mov", "video/quicktime"),
            ("a.CR3", "image/x-dcraw"),
            ("a.md", "text/markdown"),
            ("a.ts", "text/plain"),
            ("a.mts", "video/vnd.dlna.mpeg-tts"),
            ("a", "application/octet-stream"),
        ] {
            assert_eq!(media_type(name), t, "{name}");
        }
    }

    #[test]
    fn targets() {
        let u = User {
            id: 1,
            username: "a b".into(),
            is_admin: false,
        };
        let t = |s: &str| target(&s.parse().unwrap(), &u).ok();
        let ok = |a: &str, b: &str| Some((a.to_string(), b.to_string()));
        assert_eq!(
            t("/remote.php/dav/files/a%20b/x%2520/%C3%BC/"),
            ok("/remote.php/dav/files/a%20b", "x%20/ü")
        );
        assert_eq!(
            t("/remote.php/dav/files/a%20b"),
            ok("/remote.php/dav/files/a%20b", "")
        );
        assert_eq!(t("/remote.php/webdav/x"), ok("/remote.php/webdav", "x"));
        assert_eq!(t("/remote.php/webdav"), ok("/remote.php/webdav", ""));
        for no in [
            "/remote.php/webdavx",
            "/remote.php/dav",
            "/remote.php/dav/files/",
            "/remote.php/dav/files/ann/x",
            "/remote.php/dav/files/%ff/x",
            "/remote.php/webdav/%ff",
            "/remote.php/webdav/a/%2e%2e/b",
        ] {
            assert_eq!(t(no), None, "{no}");
        }
    }
}
