//! What a user starred. Kept by the row of the file or folder (`nodes.id`),
//! so a rename or a move keeps it; deleting the item ends it.

use crate::error::{ApiError, ApiResult};
use crate::mounts::Mount;
use crate::state::AppState;
use crate::vfs;

/// Star (or not) what is at `rel` of the user's mount `m`: the mount itself
/// if that is empty. The root can't be starred.
pub async fn set(st: &AppState, user_id: i64, m: &Mount, rel: &str, on: bool) -> ApiResult<()> {
    let (node, mount) = match rel {
        "" if m.path.is_empty() => return Err(ApiError::Forbidden),
        "" => (None, Some(m.id)),
        _ => {
            let id = vfs::node_id(st, m.volume_id, rel).await?;
            (Some(id.ok_or(ApiError::NotFound)?), None)
        }
    };
    let q = if on {
        // (Nothing, if it is gone by now.)
        "INSERT INTO favorites (user_id, node_id, mount_id)
         SELECT $1, $2, $3
         WHERE EXISTS (SELECT 1 FROM nodes WHERE id = $2) OR EXISTS (SELECT 1 FROM mounts WHERE id = $3)
         ON CONFLICT DO NOTHING"
    } else {
        "DELETE FROM favorites WHERE user_id = $1 AND (node_id = $2 OR mount_id = $3)"
    };
    sqlx::query(q)
        .bind(user_id)
        .bind(node)
        .bind(mount)
        .execute(&st.db)
        .await?;
    Ok(())
}

/// The user's starred rows (`nodes.id`) and mounts.
pub async fn of(st: &AppState, user_id: i64) -> ApiResult<Vec<(Option<i64>, Option<i64>)>> {
    Ok(
        sqlx::query_as("SELECT node_id, mount_id FROM favorites WHERE user_id = $1")
            .bind(user_id)
            .fetch_all(&st.db)
            .await?,
    )
}

/// An item was copied, to be deleted where it was (a move to another
/// storage): its stars go with it.
pub async fn carry(st: &AppState, from: (&Mount, &str), to: (&Mount, &str)) -> ApiResult<()> {
    let a = vfs::node_id(st, from.0.volume_id, from.1).await?;
    let b = vfs::node_id(st, to.0.volume_id, to.1).await?;
    let mut tx = st.db.begin().await?;
    // Nothing was there: stars it has are of something gone from the disk.
    sqlx::query("DELETE FROM favorites WHERE node_id = $1")
        .bind(b)
        .execute(&mut *tx)
        .await?;
    // (The old ones go with the old row.)
    sqlx::query(
        "INSERT INTO favorites (user_id, node_id, created_at)
         SELECT f.user_id, n.id, f.created_at FROM favorites f, nodes n
         WHERE f.node_id = $1 AND n.id = $2
         ON CONFLICT DO NOTHING",
    )
    .bind(a)
    .bind(b)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(())
}
