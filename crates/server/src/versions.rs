//! Earlier versions of files on hashed volumes (`file_versions`).
//!
//! `vfs::put_hashed_file_if` keeps the content a write replaces; this module
//! lists, serves, restores and deletes those versions, and thins them out in
//! the hourly background job (`prune`).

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
use crate::state::AppState;
use crate::vfs::{self, Node};

/// One earlier version of a file.
#[derive(Serialize, sqlx::FromRow, utoipa::ToSchema)]
pub struct Version {
    pub id: i64,
    pub size: i64,
    /// The file's modification time while this was its content.
    pub mtime: DateTime<Utc>,
    /// When this content was replaced.
    pub created_at: DateTime<Utc>,
    /// The version's ETag, as `/api/files/content` gave it for this content.
    pub etag: String,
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

/// The file at `path` in the user's tree: its mount, path in the mount, and
/// node id. `None` for a file on a raw mount (no versions there yet).
async fn file(st: &AppState, user_id: i64, path: &str) -> ApiResult<(Mount, String, Option<i64>)> {
    let path = paths::normalize(path)?;
    let (m, rel) = mounts::resolve(st, user_id, &path).await?;
    let node = vfs::stat(st, &m, &rel).await?;
    if node.is_dir {
        return Err(bad("folders have no versions"));
    }
    if !m.is_hashed() {
        return Ok((m, rel, None));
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
    Ok((m, rel, Some(id)))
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
/// first. `supported` is false on storage that keeps none.
pub async fn list(
    State(st): State<AppState>,
    AuthUser(u): AuthUser,
    Query(q): Query<PathQuery>,
) -> ApiResult<Json<serde_json::Value>> {
    let (m, _, node_id) = file(&st, u.id, &q.path).await?;
    let Some(node_id) = node_id else {
        return Ok(Json(json!({ "versions": [], "supported": false })));
    };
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
            id,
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
    Ok(Json(json!({ "versions": versions, "supported": true })))
}

/// `GET /api/files/versions/{id}/content?path=`: a version's bytes, served
/// like `/api/files/content` (Range, sniffed type, as an attachment with
/// `download`).
pub async fn content(
    State(st): State<AppState>,
    AuthUser(u): AuthUser,
    Path(id): Path<i64>,
    Query(q): Query<PathQuery>,
    headers: HeaderMap,
) -> ApiResult<Response> {
    let (m, rel, node_id) = file(&st, u.id, &q.path).await?;
    let row = row(&st, &m, node_id, id).await?;
    let name = paths::split(&rel).map(|(_, n)| n).unwrap_or_default();
    let node = row.node(name);
    let purpose = safe::Purpose::Content {
        download: q.download.is_some(),
    };
    files::serve(&st, &m, &rel, &node, &headers, purpose).await
}

/// `POST /api/files/versions/{id}/restore?path=`: make a version the file's
/// content again. The content it replaces becomes a version itself. With
/// `If-Match`, only if the file is still at that version.
pub async fn restore(
    State(st): State<AppState>,
    AuthUser(u): AuthUser,
    Path(id): Path<i64>,
    Query(q): Query<PathQuery>,
    headers: HeaderMap,
) -> ApiResult<Response> {
    let (m, rel, node_id) = file(&st, u.id, &q.path).await?;
    vfs::ensure_writable(&st, &m).await?;
    let row = row(&st, &m, node_id, id).await?;
    // Only into this same file (not another one moved to its path since),
    // and with If-Match only if it is still at that version.
    let expect = vfs::Expect::Node {
        id: node_id.ok_or(ApiError::NotFound)?,
        etag: match headers.get(header::IF_MATCH) {
            Some(v) => Some(files::single_etag(v)?),
            None => None,
        },
    };
    // Refresh the blobs first: GC never takes a blob refreshed within its
    // grace period, so they stay until the file references them again.
    if !vfs::touch_blobs(&st, m.volume_id, &row.chunks)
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
        &st,
        &m,
        &rel,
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

/// `DELETE /api/files/versions/{id}?path=`: forget a version (its blobs go
/// with the next GC unless something else uses them).
pub async fn delete(
    State(st): State<AppState>,
    AuthUser(u): AuthUser,
    Path(id): Path<i64>,
    Query(q): Query<PathQuery>,
) -> ApiResult<Json<serde_json::Value>> {
    let (m, _, node_id) = file(&st, u.id, &q.path).await?;
    vfs::ensure_writable(&st, &m).await?;
    let node_id = node_id.ok_or(ApiError::NotFound)?;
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
