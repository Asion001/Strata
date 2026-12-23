//! Previews for the apps: the web app's thumbnails, by file id or path.

use axum::extract::{Path, Query, State};
use axum::http::header::CACHE_CONTROL;
use axum::http::{HeaderMap, HeaderValue};
use axum::response::Response;
use serde::Deserialize;
use strata_storage::paths;

use super::NcUser;
use crate::error::{ApiError, ApiResult};
use crate::mounts;
use crate::state::AppState;
use crate::{thumbs, vfs};

/// Whether `get` will have a preview for a file (its listing says so).
pub fn has_preview(name: &str, size: i64) -> bool {
    thumbs::is_thumbable(name) && size <= thumbs::MAX_SOURCE
}

#[derive(Deserialize)]
pub struct PreviewQuery {
    #[serde(rename = "fileId")]
    file_id: Option<i64>,
    file: Option<String>,
    x: Option<u32>,
    y: Option<u32>,
}

/// `GET /index.php/core/preview?fileId=` (or `file=`, a path), `&x=&y=`.
pub async fn get(
    State(st): State<AppState>,
    NcUser(u, _): NcUser,
    Query(q): Query<PreviewQuery>,
    headers: HeaderMap,
) -> ApiResult<Response> {
    let path = match (q.file_id, q.file) {
        (Some(id), _) => path_of(&st, u.id, id).await?,
        (None, Some(f)) => paths::normalize(&f)?,
        (None, None) => return Err(ApiError::NotFound),
    };
    let size = q.x.unwrap_or(256).max(q.y.unwrap_or(0));
    respond(&st, u.id, &path, size, &headers).await
}

/// `GET /index.php/apps/files/api/v1/thumbnail/{x}/{y}/{path}`
pub async fn thumbnail(
    State(st): State<AppState>,
    NcUser(u, _): NcUser,
    Path((x, y, file)): Path<(u32, u32, String)>,
    headers: HeaderMap,
) -> ApiResult<Response> {
    respond(&st, u.id, &paths::normalize(&file)?, x.max(y), &headers).await
}

async fn respond(
    st: &AppState,
    user: i64,
    path: &str,
    size: u32,
    headers: &HeaderMap,
) -> ApiResult<Response> {
    let (m, rel) = mounts::resolve(st, user, path).await?;
    let node = vfs::stat(st, &m, &rel).await?;
    match thumbs::thumbnail(st, &m, &rel, &node, size, headers).await {
        // (None for this file: the apps show an icon.)
        Err(ApiError::BadRequest(_)) => Err(ApiError::NotFound),
        // (Asked about each time: the address stays the same when the file
        // changes, unlike the web app's.)
        Ok(mut resp) => {
            resp.headers_mut()
                .insert(CACHE_CONTROL, HeaderValue::from_static("private, no-cache"));
            Ok(resp)
        }
        Err(e) => Err(e),
    }
}

/// Where the file with this id is in the user's tree, if it is in it.
async fn path_of(st: &AppState, user: i64, id: i64) -> ApiResult<String> {
    let (volume, parent, name): (i64, String, String) =
        sqlx::query_as("SELECT volume_id, parent, name FROM nodes WHERE id = $1")
            .bind(id)
            .fetch_optional(&st.db)
            .await?
            .ok_or(ApiError::NotFound)?;
    let rel = paths::join(&parent, &name);
    for m in mounts::user_mounts(st, user).await?.iter() {
        if m.volume_id != volume {
            continue;
        }
        let path = paths::join(&m.path, &rel);
        // (Unless another mount covers it.)
        if let Ok((on, _)) = mounts::resolve(st, user, &path).await
            && on.id == m.id
        {
            return Ok(path);
        }
    }
    Err(ApiError::NotFound)
}
