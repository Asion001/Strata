//! Earlier versions of files: on hashed volumes those Strata keeps
//! (`file_versions`), on raw mounts those the storage keeps (`snapshots`).
//!
//! `vfs::put_hashed_file_if` keeps the content a write replaces; this module
//! lists, serves, restores and deletes those versions, and thins them out in
//! the hourly background job (`prune`). The storage's own versions are only
//! listed, served and restored from.

use std::collections::HashSet;

use axum::Json;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, header};
use axum::response::{IntoResponse, Response};
use chrono::{DateTime, Utc};
use futures::TryStreamExt;
use serde::Serialize;
use serde_json::json;
use strata_storage::{Hash, paths};

use crate::auth::AuthUser;
use crate::error::{ApiError, ApiResult, bad, conflict};
use crate::files::{self, PathQuery};
use crate::mounts::{self, Mount};
use crate::safe;
use crate::snapshots::{self, NativeVersion, Source};
use crate::state::AppState;
use crate::vfs::{self, Node};

/// One earlier version of a file.
#[derive(Serialize, utoipa::ToSchema)]
pub struct Version {
    /// Kept by Strata: a number. Kept by the storage: `snap:<set>:<name>` or
    /// `s3:<version id>`.
    pub id: String,
    /// Who keeps it. Only Strata's own versions can be deleted.
    pub source: Source,
    /// The snapshot's name, for a snapshot.
    pub label: Option<String>,
    pub size: i64,
    /// The file's modification time while this was its content.
    pub mtime: DateTime<Utc>,
    /// When this content was replaced (for a snapshot: when it was taken).
    pub created_at: DateTime<Utc>,
    /// The version's ETag, as its content route gives it.
    pub etag: String,
}

impl Version {
    fn native(v: &NativeVersion) -> Self {
        Self {
            id: v.id.clone(),
            source: v.source,
            label: v.label.clone(),
            size: v.size,
            mtime: v.mtime,
            created_at: v.taken,
            etag: vfs::etag_for(&v.node("")),
        }
    }
}

/// A version id: Strata's own (a number), or one the storage keeps.
enum Id {
    Strata(i64),
    Native(String),
}

impl Id {
    fn parse(id: &str) -> ApiResult<Self> {
        if let Ok(n) = id.parse::<i64>() {
            return Ok(Self::Strata(n));
        }
        if id.starts_with("snap:") || id.starts_with("s3:") {
            return Ok(Self::Native(id.to_string()));
        }
        Err(ApiError::NotFound)
    }
}

/// id, size, mtime, created_at, stored etag.
type ListRow = (i64, i64, DateTime<Utc>, DateTime<Utc>, Option<String>);

#[derive(sqlx::FromRow)]
struct Row {
    size: i64,
    mtime: DateTime<Utc>,
    etag: Option<String>,
    chunks: Vec<Vec<u8>>,
    chunk_sizes: Vec<i64>,
}

impl Row {
    fn node(self, name: &str) -> Node {
        Node {
            name: name.to_string(),
            is_dir: false,
            size: self.size,
            mtime: self.mtime,
            etag: self.etag,
            chunks: Some(self.chunks),
            chunk_sizes: Some(self.chunk_sizes),
        }
    }
}

/// The file at `path` in the user's tree.
struct File {
    m: Mount,
    rel: String,
    /// Its `nodes.id` on a hashed mount (none on a raw one).
    node_id: Option<i64>,
    node: Node,
}

impl File {
    fn name(&self) -> &str {
        paths::split(&self.rel).map(|(_, n)| n).unwrap_or_default()
    }

    async fn native(&self, st: &AppState, id: &str) -> ApiResult<NativeVersion> {
        if self.m.is_hashed() {
            return Err(ApiError::NotFound);
        }
        snapshots::find(st, &self.m, &self.rel, id).await
    }
}

async fn file(st: &AppState, user_id: i64, path: &str) -> ApiResult<File> {
    let path = paths::normalize(path)?;
    let (m, rel) = mounts::resolve(st, user_id, &path).await?;
    let node = vfs::stat(st, &m, &rel).await?;
    if node.is_dir {
        return Err(bad("folders have no versions"));
    }
    if !m.is_hashed() {
        return Ok(File {
            m,
            rel,
            node_id: None,
            node,
        });
    }
    let (parent, name) = paths::split(&rel).ok_or_else(|| bad("this is a mount point"))?;
    let id: i64 = sqlx::query_scalar(
        "SELECT id FROM nodes WHERE volume_id = $1 AND parent = $2 AND name = $3 AND NOT is_dir",
    )
    .bind(m.volume_id)
    .bind(parent)
    .bind(name)
    .fetch_optional(&st.db)
    .await?
    .ok_or(ApiError::NotFound)?;
    Ok(File {
        m,
        rel,
        node_id: Some(id),
        node,
    })
}

/// A version of this file, or 404 (another file's version counts as none).
async fn row(st: &AppState, m: &Mount, node_id: Option<i64>, id: i64) -> ApiResult<Row> {
    let node_id = node_id.ok_or(ApiError::NotFound)?;
    sqlx::query_as(
        "SELECT size, mtime, coalesce(etag, substr(encode(content_hash, 'hex'), 1, 32)) AS etag, chunks, chunk_sizes FROM file_versions
         WHERE id = $1 AND volume_id = $2 AND node_id = $3",
    )
    .bind(id)
    .bind(m.volume_id)
    .bind(node_id)
    .fetch_optional(&st.db)
    .await?
    .ok_or(ApiError::NotFound)
}

/// `GET /api/files/versions?path=`: the file's earlier versions, newest
/// first. `supported` is false on storage that keeps none; `etag` is the
/// file's version now, for a restore's If-Match.
pub async fn list(
    State(st): State<AppState>,
    AuthUser(u): AuthUser,
    Query(q): Query<PathQuery>,
) -> ApiResult<Json<serde_json::Value>> {
    let f = file(&st, u.id, &q.path).await?;
    let Some(node_id) = f.node_id else {
        let native = snapshots::list(&st, &f.m, &f.rel, &f.node).await?;
        let keeper = native.as_ref().map(|(s, _)| *s);
        let versions: Vec<Version> = native
            .iter()
            .flat_map(|(_, v)| v)
            .map(Version::native)
            .collect();
        return Ok(Json(json!({
            "versions": versions, "supported": keeper.is_some(), "keeper": keeper,
            "etag": vfs::etag_for(&f.node),
        })));
    };
    let etag = vfs::etag_for(&f.node);
    let m = f.m;
    let rows: Vec<ListRow> = sqlx::query_as(
        "SELECT id, size, mtime, created_at, coalesce(etag, substr(encode(content_hash, 'hex'), 1, 32)) FROM file_versions
         WHERE volume_id = $1 AND node_id = $2 ORDER BY created_at DESC, id DESC",
    )
    .bind(m.volume_id)
    .bind(node_id)
    .fetch_all(&st.db)
    .await?;
    let versions: Vec<Version> = rows
        .into_iter()
        .map(|(id, size, mtime, created_at, etag)| Version {
            id: id.to_string(),
            source: Source::Strata,
            label: None,
            size,
            mtime,
            created_at,
            etag: vfs::etag_for(&Node {
                name: String::new(),
                is_dir: false,
                size,
                mtime,
                etag,
                chunks: Some(Vec::new()),
                chunk_sizes: None,
            }),
        })
        .collect();
    Ok(Json(
        json!({ "versions": versions, "supported": true, "keeper": Source::Strata, "etag": etag }),
    ))
}

/// `GET /api/files/versions/{id}/content?path=`: a version's bytes, served
/// like `/api/files/content` (Range, sniffed type, as an attachment with
/// `download`).
pub async fn content(
    State(st): State<AppState>,
    AuthUser(u): AuthUser,
    Path(id): Path<String>,
    Query(q): Query<PathQuery>,
    headers: HeaderMap,
) -> ApiResult<Response> {
    let f = file(&st, u.id, &q.path).await?;
    let purpose = safe::Purpose::Content {
        download: q.download.is_some(),
    };
    match Id::parse(&id)? {
        Id::Strata(id) => {
            let node = row(&st, &f.m, f.node_id, id).await?.node(f.name());
            files::serve(&st, &f.m, &f.rel, &node, &headers, purpose).await
        }
        Id::Native(id) => {
            let v = f.native(&st, &id).await?;
            let node = v.node(f.name());
            let origin = files::Origin::Native(&v);
            files::serve_from(&st, &f.m, &f.rel, &node, &headers, purpose, origin).await
        }
    }
}

/// `POST /api/files/versions/{id}/restore?path=`: make a version the file's
/// content again. The content it replaces becomes a version itself. With
/// `If-Match`, only if the file is still at that version.
pub async fn restore(
    State(st): State<AppState>,
    AuthUser(u): AuthUser,
    Path(id): Path<String>,
    Query(q): Query<PathQuery>,
    headers: HeaderMap,
) -> ApiResult<Response> {
    let f = file(&st, u.id, &q.path).await?;
    vfs::ensure_writable(&st, &f.m).await?;
    // (`If-Match: *` asks only that the file be there, as without one.)
    let if_match = match headers.get(header::IF_MATCH) {
        Some(v) => Some(files::single_etag(v)?).filter(|t| t != "*"),
        None => None,
    };
    let node = match Id::parse(&id)? {
        Id::Strata(id) => restore_strata(&st, &f, id, if_match).await?,
        Id::Native(id) => {
            let v = f.native(&st, &id).await?;
            // Through the normal raw write (journal, conflicts), into the
            // file where it is: with If-Match only if it is still at that
            // version (never one whose metadata can miss a change, unless
            // X-Strata-Base-Hash says what it holds), else as long as it is
            // there at all.
            let expect = match (if_match, files::base_hash(&headers)?) {
                (Some(etag), Some(base)) => vfs::Expect::Etag {
                    etag,
                    base: Some(base),
                },
                (Some(etag), None) => vfs::Expect::Version(etag),
                (None, _) => vfs::Expect::Present,
            };
            let bytes = snapshots::read_all(&v, &st, &f.m).await?;
            let how = vfs::How {
                mtime: None,
                make_parent: false,
            };
            vfs::write_stream_if(&st, &f.m, &f.rel, bytes, how, &expect)
                .await?
                .1
        }
    };
    let etag = vfs::etag_for(&node);
    let path = paths::normalize(&q.path)?;
    let mut resp = Json(json!({
        "path": path, "size": node.size, "mtime": node.mtime, "etag": etag,
    }))
    .into_response();
    if let Ok(v) = header::HeaderValue::from_str(&etag) {
        resp.headers_mut().insert(header::ETAG, v);
    }
    Ok(resp)
}

/// Restore one of Strata's own versions (a hashed mount).
async fn restore_strata(
    st: &AppState,
    f: &File,
    id: i64,
    if_match: Option<String>,
) -> ApiResult<Node> {
    let (m, rel, node_id) = (&f.m, &f.rel, f.node_id);
    let row = row(st, m, node_id, id).await?;
    // Only into this same file (not another one moved to its path since),
    // and with If-Match only if it is still at that version.
    let expect = vfs::Expect::Node {
        id: node_id.ok_or(ApiError::NotFound)?,
        etag: if_match,
    };
    // Refresh the blobs first: GC never takes a blob refreshed within its
    // grace period, so they stay until the file references them again.
    if !vfs::touch_blobs(st, m.volume_id, &row.chunks)
        .await?
        .is_empty()
    {
        return Err(conflict("this version's content is no longer stored"));
    }
    let chunks: Vec<Hash> = row
        .chunks
        .iter()
        .map(|c| Hash::from_slice(c).ok_or_else(|| conflict("this version is damaged")))
        .collect::<ApiResult<_>>()?;
    let (_, node) = vfs::put_hashed_file_if(
        st,
        m,
        rel,
        &chunks,
        &row.chunk_sizes,
        // (Into the file where it is: never a folder made again.)
        vfs::How {
            mtime: None,
            make_parent: false,
        },
        &expect,
    )
    .await?;
    Ok(node)
}

/// `DELETE /api/files/versions/{id}?path=`: forget a version (its blobs go
/// with the next GC unless something else uses them).
pub async fn delete(
    State(st): State<AppState>,
    AuthUser(u): AuthUser,
    Path(id): Path<String>,
    Query(q): Query<PathQuery>,
) -> ApiResult<Json<serde_json::Value>> {
    let f = file(&st, u.id, &q.path).await?;
    let id = match Id::parse(&id)? {
        Id::Strata(id) => id,
        Id::Native(id) => {
            // (404 for one that isn't this file's, like Strata's own.)
            f.native(&st, &id).await?;
            return Err(bad("versions the storage keeps can't be removed here"));
        }
    };
    let m = f.m;
    vfs::ensure_writable(&st, &m).await?;
    let node_id = f.node_id.ok_or(ApiError::NotFound)?;
    let gone =
        sqlx::query("DELETE FROM file_versions WHERE id = $1 AND volume_id = $2 AND node_id = $3")
            .bind(id)
            .bind(m.volume_id)
            .bind(node_id)
            .execute(&st.db)
            .await?
            .rows_affected();
    if gone == 0 {
        return Err(ApiError::NotFound);
    }
    Ok(Json(json!({})))
}

// ---------------------------------------------------------------- retention

/// How far apart kept versions are, by age (seconds): at most one per slot
/// of `step` seconds while younger than `until`. Older than the last: one a
/// week.
const STEPS: [(i64, i64); 5] = [
    (10, 2),
    (60, 10),
    (3600, 60),
    (86_400, 3600),
    (30 * 86_400, 86_400),
];
const WEEK: i64 = 7 * 86_400;

fn step(age: i64) -> i64 {
    STEPS
        .iter()
        .find(|(until, _)| age < *until)
        .map_or(WEEK, |(_, step)| *step)
}

/// Of one file's versions (replacement times, newest first), which to keep:
/// the newest of each slot (slots widen with age, see `STEPS`), none older
/// than `max_days` (0: no limit).
pub fn keep(created: &[DateTime<Utc>], now: DateTime<Utc>, max_days: i64) -> Vec<bool> {
    let mut seen = HashSet::new();
    created
        .iter()
        .map(|t| {
            let age = (now - *t).num_seconds().max(0);
            if max_days > 0 && age > max_days * 86_400 {
                return false;
            }
            let step = step(age);
            seen.insert((step, t.timestamp().div_euclid(step)))
        })
        .collect()
}

/// The hourly job: thin out every file's versions (`keep`), then drop the
/// versions of files that are gone for good (in neither the tree nor the
/// trash). Returns how many versions went.
pub async fn prune(st: &AppState) -> anyhow::Result<usize> {
    let now = Utc::now();
    let mut doomed: Vec<i64> = Vec::new();
    {
        let mut rows = sqlx::query_as::<_, (i64, i64, i64, DateTime<Utc>)>(
            "SELECT id, volume_id, node_id, created_at FROM file_versions
             ORDER BY volume_id, node_id, created_at DESC, id DESC",
        )
        .fetch(&st.db);
        let mut file: Option<(i64, i64)> = None;
        let mut ids: Vec<i64> = Vec::new();
        let mut times: Vec<DateTime<Utc>> = Vec::new();
        let mut settle = |ids: &mut Vec<i64>, times: &mut Vec<DateTime<Utc>>| {
            let kept = keep(times, now, st.cfg.versions_max_days);
            doomed.extend(ids.iter().zip(kept).filter(|(_, k)| !k).map(|(id, _)| *id));
            ids.clear();
            times.clear();
        };
        while let Some((id, volume_id, node_id, created_at)) = rows.try_next().await? {
            if file != Some((volume_id, node_id)) {
                settle(&mut ids, &mut times);
                file = Some((volume_id, node_id));
            }
            ids.push(id);
            times.push(created_at);
        }
        settle(&mut ids, &mut times);
    }
    let mut removed = 0;
    for batch in doomed.chunks(1000) {
        removed += sqlx::query("DELETE FROM file_versions WHERE id = ANY($1)")
            .bind(batch)
            .execute(&st.db)
            .await?
            .rows_affected() as usize;
    }
    removed += sqlx::query(
        "DELETE FROM file_versions v
         WHERE NOT EXISTS (SELECT 1 FROM nodes n WHERE n.id = v.node_id AND n.volume_id = v.volume_id)
           AND NOT EXISTS (SELECT 1 FROM trash_nodes t WHERE t.node_id = v.node_id AND t.volume_id = v.volume_id)",
    )
    .execute(&st.db)
    .await?
    .rows_affected() as usize;
    Ok(removed)
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Duration;

    #[test]
    fn thinning_widens_with_age() {
        let now = DateTime::from_timestamp(1_800_000_000, 0).unwrap();
        let ago = |s: i64| now - Duration::seconds(s);
        // Saved every second for 5 s: one per 2 s slot.
        let t: Vec<_> = (0..5).map(ago).collect();
        let k = keep(&t, now, 0);
        assert_eq!(k.iter().filter(|k| **k).count(), 3, "{k:?}");
        assert!(k[0], "the newest is always kept");
        // Every minute for two hours: 60 in the first hour, then one an hour.
        let t: Vec<_> = (0..120).map(|m| ago(m * 60 + 30)).collect();
        let n = keep(&t, now, 0).iter().filter(|k| **k).count();
        assert!((60..=62).contains(&n), "{n}");
        // Daily for 60 days: 30ish days of dailies, then weeklies.
        let t: Vec<_> = (1..=60).map(|d| ago(d * 86_400 + 7)).collect();
        let n = keep(&t, now, 0).iter().filter(|k| **k).count();
        assert!((33..=36).contains(&n), "{n}");
        // The age limit drops what is older, however sparse.
        let t = [ago(86_400), ago(40 * 86_400)];
        assert_eq!(keep(&t, now, 30), [true, false]);
        assert_eq!(keep(&t, now, 0), [true, true]);
    }

    #[test]
    fn steps_by_age() {
        assert_eq!(step(0), 2);
        assert_eq!(step(10), 10);
        assert_eq!(step(59), 10);
        assert_eq!(step(60), 60);
        assert_eq!(step(3600), 3600);
        assert_eq!(step(86_400), 86_400);
        assert_eq!(step(30 * 86_400), WEEK);
    }
}
