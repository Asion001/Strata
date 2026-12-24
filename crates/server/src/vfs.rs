//! The virtual file system: a user's tree stitched together from mounts.
//!
//! * HASHED volumes keep their tree only in `nodes`; file content is a list
//!   of blobs in the volume's content-addressed store.
//! * RAW volumes mirror backend folders; `nodes` is a listing cache refreshed
//!   by scanning (on access after `raw_ttl_secs`, or a full rescan).

use std::collections::HashSet;
use std::io;
use std::pin::Pin;

use bytes::Bytes;
use chrono::{DateTime, Utc};
use futures::{Stream, StreamExt};
use opendal::{ErrorKind, Operator};
use serde::Serialize;
use strata_storage::chunker::StreamChunker;
use strata_storage::hashed::manifest_hash;
use strata_storage::{Hash, HashedStore, paths};

use crate::error::{ApiError, ApiResult, bad, conflict, io_error};
use crate::journal::{self, Change};
use crate::mounts::{self, Mount};
use crate::state::AppState;

pub type ByteStream = Pin<Box<dyn Stream<Item = io::Result<Bytes>> + Send>>;

#[derive(Clone, Debug, Serialize, sqlx::FromRow, utoipa::ToSchema)]
pub struct Entry {
    /// Its row's id (None: a mount point).
    #[serde(skip)]
    pub id: Option<i64>,
    pub name: String,
    pub is_dir: bool,
    pub size: i64,
    pub mtime: DateTime<Utc>,
    pub etag: Option<String>,
    /// Set when this entry is a mount point.
    pub mount_id: Option<i64>,
    /// A mount point whose storage is offline (it stays in the listing).
    pub offline: bool,
}

#[derive(Clone, Debug, sqlx::FromRow)]
pub struct Node {
    pub name: String,
    pub is_dir: bool,
    pub size: i64,
    pub mtime: DateTime<Utc>,
    pub etag: Option<String>,
    pub chunks: Option<Vec<Vec<u8>>>,
    pub chunk_sizes: Option<Vec<i64>>,
}

/// Escape a string for use as a LIKE prefix.
pub(crate) fn like_escape(s: &str) -> String {
    s.replace('\\', "\\\\")
        .replace('%', "\\%")
        .replace('_', "\\_")
}

pub(crate) fn backend_path(m: &Mount, rel: &str, is_dir: bool) -> String {
    let p = paths::join(&m.base_path, rel);
    match (p.is_empty(), is_dir) {
        (true, _) => "/".into(),
        (false, true) => format!("{p}/"),
        (false, false) => p,
    }
}

/// Serialises tree changes of one volume (across server instances), so the
/// journal records them in the order they happened. Held as a transaction
/// with a transaction-level advisory lock: dropping it releases the lock.
///
/// Waiters first queue on an in-process mutex, so at most one task per volume
/// and instance holds a database connection while waiting for the advisory
/// lock (otherwise many waiters could exhaust the pool and starve the holder).
pub struct VolumeLock(
    sqlx::Transaction<'static, sqlx::Postgres>,
    #[allow(dead_code)]
    (
        Vec<tokio::sync::OwnedMutexGuard<()>>,
        tokio::sync::OwnedSemaphorePermit,
    ), // held until release/drop
);

pub async fn lock_volume(st: &AppState, volume_id: i64) -> ApiResult<VolumeLock> {
    lock_volumes(st, &[volume_id]).await
}

/// Lock several volumes at once (always in ascending id order, so two
/// multi-locks can't deadlock; single locks are a special case of it).
/// One permit and one transaction cover them all.
pub async fn lock_volumes(st: &AppState, ids: &[i64]) -> ApiResult<VolumeLock> {
    let mut ids = ids.to_vec();
    ids.sort_unstable();
    ids.dedup();
    let mut guards = Vec::with_capacity(ids.len());
    for id in &ids {
        let local = st.volume_locks.entry(*id).or_default().clone();
        guards.push(local.lock_owned().await);
    }
    // Cap concurrent holders well below the pool size, so every holder can
    // still get the extra connections its locked work needs.
    let permit = st
        .lock_permits
        .clone()
        .acquire_owned()
        .await
        .map_err(|e| ApiError::Internal(e.into()))?;
    let mut tx = st.db.begin().await?;
    for id in &ids {
        sqlx::query("SELECT pg_advisory_xact_lock(1398035009, $1::int4)")
            .bind(*id as i32)
            .execute(&mut *tx)
            .await?;
    }
    Ok(VolumeLock(tx, (guards, permit)))
}

impl VolumeLock {
    pub async fn release(self) -> ApiResult<()> {
        self.0.commit().await?;
        Ok(())
    }
}

/// No raw mount exposes a `.strata-probe` folder (the health probes'
/// folder, at any connection's root), at any depth: another connection's
/// root, with its probe folder, can lie inside this one. A raw local mount
/// doesn't expose the folders where local connections stage atomic writes
/// (`.strata-tmp`) and keep deleted items (`.strata-trash`), but only those
/// right inside a local connection's folder (this one's, or one below it):
/// the same name deeper down is someone's own folder and stays theirs. The
/// server's own state lives outside the storage base.
pub async fn is_reserved(st: &AppState, m: &Mount, rel: &str) -> ApiResult<bool> {
    if m.is_hashed() {
        return Ok(false);
    }
    reserved_in(
        st,
        m.connection_id,
        &m.connection_kind,
        &paths::join(&m.base_path, rel),
    )
    .await
}

/// `is_reserved` for a path inside connection `connection_id` (of kind
/// `kind`), such as a mount's base folder.
pub async fn reserved_in(
    st: &AppState,
    connection_id: i64,
    kind: &str,
    full: &str,
) -> ApiResult<bool> {
    if strata_storage::backend::has_probe_component(full) {
        return Ok(true);
    }
    if kind != "local" || !strata_storage::backend::has_reserved_component(full) {
        return Ok(false);
    }
    // The folders the reserved names are in, relative to this connection.
    let parts: Vec<&str> = full.split('/').collect();
    let holders: Vec<String> = (0..parts.len())
        .filter(|&i| strata_storage::backend::is_reserved_name(parts[i]))
        .map(|i| parts[..i].join("/"))
        .collect();
    if holders.iter().any(|h| h.is_empty()) {
        return Ok(true);
    }
    // Below the root: only where another local connection has its folder.
    // (Not cached: the names are rare, and connections change.)
    Ok(sqlx::query_scalar(
        "SELECT EXISTS (
           SELECT 1 FROM connections c JOIN connections o
             ON o.storage_id = c.storage_id AND o.kind = 'local'
           WHERE c.id = $1 AND o.storage_folder IN (
             SELECT CASE WHEN c.storage_folder = '' THEN h ELSE c.storage_folder || '/' || h END
             FROM unnest($2::text[]) AS h))",
    )
    .bind(connection_id)
    .bind(&holders)
    .fetch_one(&st.db)
    .await?)
}

/// Does a raw local folder hold another local connection's folder (is it
/// one, or above one)? Such a folder isn't moved or deleted through this
/// connection: the other one would lose its files, and its trash and
/// staging folders would no longer be right inside a connection's folder,
/// so nothing would hide them (see `is_reserved`).
pub async fn holds_connection(st: &AppState, m: &Mount, rel: &str) -> ApiResult<bool> {
    let full = paths::join(&m.base_path, rel);
    if m.is_hashed() || m.connection_kind != "local" || full.is_empty() {
        return Ok(false);
    }
    Ok(sqlx::query_scalar(
        "SELECT EXISTS (
           SELECT 1 FROM connections c JOIN connections o
             ON o.storage_id = c.storage_id AND o.kind = 'local' AND o.id <> c.id
           CROSS JOIN LATERAL (SELECT CASE WHEN c.storage_folder = '' THEN $2
                                           ELSE c.storage_folder || '/' || $2 END AS f) AS x
           WHERE c.id = $1 AND (o.storage_folder = x.f OR starts_with(o.storage_folder, x.f || '/')))",
    )
    .bind(m.connection_id)
    .bind(&full)
    .fetch_one(&st.db)
    .await?)
}

fn holds_connection_error() -> ApiError {
    conflict(
        "another storage connection has its folder in here; it can't be moved or deleted this way",
    )
}

pub async fn hashed_store(st: &AppState, m: &Mount) -> ApiResult<HashedStore> {
    Ok(HashedStore::new(
        st.operator(m.connection_id).await?,
        &m.base_path,
    ))
}

async fn op(st: &AppState, m: &Mount) -> ApiResult<Operator> {
    st.operator(m.connection_id).await
}

/// Refuse up front when a mount's storage cannot be written, before a
/// multi-step operation leaves half its work behind: a read-only local
/// folder, or storage that is offline (503, also for changes kept only in
/// the database, such as folders, moves and deletes in a hashed mount).
pub async fn ensure_writable(st: &AppState, m: &Mount) -> ApiResult<()> {
    st.ensure_online(m.connection_id)?;
    if connection_writable(st, m.connection_id).await? {
        Ok(())
    } else {
        Err(ApiError::ReadOnly)
    }
}

/// Which of these connections take changes, as far as is known: without
/// asking the storage (which may hang), for what a client is only shown.
pub async fn known_writable(
    st: &AppState,
    ids: impl IntoIterator<Item = i64>,
) -> ApiResult<HashSet<i64>> {
    let ids: Vec<i64> = ids.into_iter().filter(|c| !st.is_offline(*c)).collect();
    let l: Vec<i64> = sqlx::query_scalar(
        "SELECT id FROM connections
         WHERE id = ANY($1) AND coalesce((capabilities->>'read_only')::bool, FALSE) = FALSE",
    )
    .bind(&ids)
    .fetch_all(&st.db)
    .await?;
    Ok(l.into_iter().collect())
}

fn no_parent() -> ApiError {
    conflict("the folder it goes in does not exist")
}

/// The folder `rel` of `m` goes in must be there (409).
async fn parent_in(st: &AppState, m: &Mount, rel: &str) -> ApiResult<()> {
    let (parent, _) = paths::split(rel).unwrap_or_default();
    match stat(st, m, parent).await {
        Ok(n) if n.is_dir => Ok(()),
        Ok(_) | Err(ApiError::NotFound) => Err(no_parent()),
        Err(e) => Err(e),
    }
}

/// The folder `path` goes in must be there (409).
pub async fn check_parent(st: &AppState, user_id: i64, path: &str) -> ApiResult<()> {
    let (parent, _) = paths::split(path).unwrap_or_default();
    let (m, rel) = mounts::resolve(st, user_id, parent).await?;
    // (As the parent of anything in it.)
    parent_in(st, &m, &paths::join(&rel, "_")).await
}

/// Can Strata write to this connection? False for read-only local folders.
pub async fn connection_writable(st: &AppState, connection_id: i64) -> ApiResult<bool> {
    Ok(st.operator(connection_id).await?.info().capability().write)
}

// ---------------------------------------------------------------- lookups

/// Metadata of one entry of a volume (no scanning).
pub async fn get_node(st: &AppState, volume_id: i64, rel: &str) -> ApiResult<Option<Node>> {
    let Some((parent, name)) = paths::split(rel) else {
        return Ok(Some(Node {
            name: String::new(),
            is_dir: true,
            size: 0,
            mtime: Utc::now(),
            etag: None,
            chunks: None,
            chunk_sizes: None,
        }));
    };
    Ok(sqlx::query_as(
        "SELECT name, is_dir, size, mtime, etag, chunks, chunk_sizes FROM nodes
         WHERE volume_id = $1 AND parent = $2 AND name = $3",
    )
    .bind(volume_id)
    .bind(parent)
    .bind(name)
    .fetch_optional(&st.db)
    .await?)
}

/// Database id of a volume entry (None for the volume root or unknown paths).
pub async fn node_id(st: &AppState, volume_id: i64, rel: &str) -> ApiResult<Option<i64>> {
    let Some((parent, name)) = paths::split(rel) else {
        return Ok(None);
    };
    Ok(sqlx::query_scalar(
        "SELECT id FROM nodes WHERE volume_id = $1 AND parent = $2 AND name = $3",
    )
    .bind(volume_id)
    .bind(parent)
    .bind(name)
    .fetch_optional(&st.db)
    .await?)
}

/// Stat a path of a mount. Raw volumes are asked directly.
pub async fn stat(st: &AppState, m: &Mount, rel: &str) -> ApiResult<Node> {
    if m.is_hashed() || rel.is_empty() {
        return get_node(st, m.volume_id, rel)
            .await?
            .ok_or(ApiError::NotFound);
    }
    let op = op(st, m).await?;
    let meta = match op.stat(&backend_path(m, rel, false)).await {
        Ok(meta) => meta,
        Err(e) if e.kind() == ErrorKind::NotFound => {
            // Might be a folder on backends that need the trailing slash.
            let dir = backend_path(m, rel, true);
            match op.stat(&dir).await {
                // Or, on S3, there only through what is in it (put there
                // by other programs).
                Err(e) if e.kind() == ErrorKind::NotFound && m.connection_kind == "s3" => {
                    match op.lister_with(&dir).limit(1).await?.next().await {
                        Some(inside) => inside.map(|_| opendal::MetadataBuilder::dir().build())?,
                        None => return Err(e.into()),
                    }
                }
                r => r?,
            }
        }
        Err(e) => return Err(e.into()),
    };
    let node = Node {
        name: paths::split(rel).unwrap().1.to_string(),
        is_dir: meta.is_dir(),
        size: meta.content_length() as i64,
        mtime: meta_mtime(&meta),
        etag: meta
            .etag()
            .map(str::to_string)
            .or_else(|| Some(raw_etag(&meta))),
        chunks: None,
        chunk_sizes: None,
    };
    // A pure read: the cache is only written under the volume lock.
    Ok(node)
}

pub(crate) fn meta_mtime(meta: &opendal::Metadata) -> DateTime<Utc> {
    meta.last_modified()
        .and_then(|t| {
            DateTime::<Utc>::from_timestamp_nanos(t.into_inner().as_nanosecond() as i64).into()
        })
        .unwrap_or_else(Utc::now)
}

/// Our own etag for raw entries whose backend gives none:
/// `<size hex>-<mtime ns hex>`.
fn raw_etag(meta: &opendal::Metadata) -> String {
    format!(
        "{:x}-{:x}",
        meta.content_length(),
        meta.last_modified()
            .map(|t| t.into_inner().as_nanosecond())
            .unwrap_or(0)
    )
}

// ---------------------------------------------------------------- listing

/// List a folder of the user's tree. For a fresh folder this is one query.
pub async fn list(st: &AppState, user_id: i64, path: &str) -> ApiResult<(Mount, Vec<Entry>)> {
    let (m, rel) = mounts::resolve(st, user_id, path).await?;
    if !m.is_hashed() {
        maybe_scan(st, &m, &rel).await?;
    }
    let entries: Vec<Entry> = sqlx::query_as(
        "SELECT n.id, n.name, n.is_dir, n.size, n.mtime, n.etag, NULL::bigint AS mount_id, FALSE AS offline
         FROM nodes n
         WHERE n.volume_id = $1 AND n.parent = $2 AND n.name !~ $5
           AND NOT EXISTS (SELECT 1 FROM mounts x WHERE x.owner_id = $3 AND x.parent_path = $4 AND x.name = n.name)
         UNION ALL
         SELECT NULL, x.name, TRUE, 0, x.created_at, NULL, x.id, c.health = 'offline'
         FROM mounts x JOIN volumes v ON v.id = x.volume_id JOIN connections c ON c.id = v.connection_id
         WHERE x.owner_id = $3 AND x.parent_path = $4 AND x.name !~ $5
         ORDER BY 3 DESC, 2",
    )
    .bind(m.volume_id)
    .bind(&rel)
    .bind(user_id)
    .bind(path)
    // (Not what a replace is writing beside the item it replaces.)
    .bind(crate::conflicts::STAGED_NAME)
    .fetch_all(&st.db)
    .await?;
    if entries.is_empty() && !rel.is_empty() {
        // Distinguish "empty folder" from "missing" / "a file".
        match get_node(st, m.volume_id, &rel).await? {
            Some(n) if n.is_dir => {}
            Some(_) => return Err(bad("not a folder")),
            None => return Err(ApiError::NotFound),
        }
    }
    Ok((m, entries))
}

/// Rescan a raw folder if its cached listing is older than the TTL. A folder
/// scanned before is answered from the cache while it is rescanned in the
/// background (see `Config::raw_background_rescan`).
pub async fn maybe_scan(st: &AppState, m: &Mount, rel: &str) -> ApiResult<()> {
    scan_if_stale(st, m, rel, st.cfg.raw_background_rescan).await
}

/// `maybe_scan`, always waiting for the rescan: for clients that aren't told
/// (over the change feed) once one in the background is done.
pub async fn scan_now_if_stale(st: &AppState, m: &Mount, rel: &str) -> ApiResult<()> {
    scan_if_stale(st, m, rel, false).await
}

async fn scan_if_stale(st: &AppState, m: &Mount, rel: &str, background: bool) -> ApiResult<()> {
    // None: never scanned; Some(fresh).
    let fresh: Option<bool> = sqlx::query_scalar(
        "SELECT scanned_at > now() - make_interval(secs => $3)
         FROM raw_scans WHERE volume_id = $1 AND dir = $2",
    )
    .bind(m.volume_id)
    .bind(rel)
    .bind(st.cfg.raw_ttl_secs as f64)
    .fetch_optional(&st.db)
    .await?;
    match fresh {
        Some(true) => {}
        Some(false) if background => rescan_in_background(st, m, rel),
        _ => {
            scan_dir_inner(st, m, rel, true).await?;
        }
    }
    Ok(())
}

/// Start a rescan of a raw folder unless one is already running. At most
/// `RESCAN_SLOTS` run at a time, so many stale opens can't queue up in front
/// of writes on the volume lock; an open that finds no free slot is answered
/// from the cache and the next open tries again.
fn rescan_in_background(st: &AppState, m: &Mount, rel: &str) {
    let Ok(slot) = st.rescan_slots.clone().try_acquire_owned() else {
        return;
    };
    let key = (m.volume_id, rel.to_string());
    if st.rescans.insert(key.clone(), ()).is_some() {
        return;
    }
    /// Clears the running mark however the task ends.
    struct Done(AppState, (i64, String));
    impl Drop for Done {
        fn drop(&mut self) {
            self.0.rescans.remove(&self.1);
        }
    }
    let done = Done(st.clone(), key);
    let (st, m, rel) = (st.clone(), m.clone(), rel.to_string());
    tokio::spawn(async move {
        let (_done, _slot) = (done, slot);
        if let Err(e) = scan_dir_inner(&st, &m, &rel, true).await {
            // The scan mark stays stale, so the next open tries again; it
            // stays (rather than being dropped) so that scan still journals.
            tracing::warn!("background rescan of volume {} {rel:?}: {e}", m.volume_id);
        }
    });
}

/// List a raw folder from the backend and reconcile the cache. Returns the
/// sub-folder names.
pub async fn scan_dir(st: &AppState, m: &Mount, rel: &str) -> ApiResult<Vec<String>> {
    scan_dir_inner(st, m, rel, false).await
}

/// A cached raw entry: name, is_dir, size, mtime, etag.
type CachedRow = (String, bool, i64, DateTime<Utc>, Option<String>);

async fn scan_dir_inner(
    st: &AppState,
    m: &Mount,
    rel: &str,
    only_if_stale: bool,
) -> ApiResult<Vec<String>> {
    // (Its tree is only in the database: the storage holds blobs, and by it
    // every file would seem to be gone.)
    if m.is_hashed() {
        return Ok(Vec::new());
    }
    // DB clock, the same one that stamps raw_scans.
    let asked_at: DateTime<Utc> = sqlx::query_scalar("SELECT now()").fetch_one(&st.db).await?;
    // Hold the volume lock from listing to reconciling, so no write or delete
    // can land between our snapshot of the backend and the cache update.
    let lock = lock_volume(st, m.volume_id).await?;
    if only_if_stale {
        // Someone may have rescanned while we waited for the lock.
        let fresh: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM raw_scans WHERE volume_id = $1 AND dir = $2 AND scanned_at > $3)",
        )
        .bind(m.volume_id)
        .bind(rel)
        .bind(asked_at)
        .fetch_one(&st.db)
        .await?;
        if fresh {
            lock.release().await?;
            return Ok(Vec::new());
        }
    }
    let op = op(st, m).await?;
    let dir = backend_path(m, rel, true);
    let listed = match op.list(&dir).await {
        Ok(l) => l,
        // Read-only storage cannot recreate a missing base folder. Report it
        // (falls through to the error below) and leave the cache untouched:
        // listing it as empty would drop every cached entry and the shares
        // pointing at them while, say, a device behind it is not mounted yet.
        Err(e)
            if e.kind() == ErrorKind::NotFound
                && rel.is_empty()
                && op.info().capability().write =>
        {
            op.create_dir(&dir).await?;
            Vec::new()
        }
        Err(e) => return Err(e.into()),
    };
    let dir_trim = dir.trim_start_matches('/');
    let mut nodes = Vec::new();
    let mut need_stat = Vec::new();
    for e in listed {
        let p = e.path().trim_start_matches('/');
        if p == dir_trim || p.is_empty() {
            continue;
        }
        let name = e.name().trim_end_matches('/').to_string();
        if paths::validate_name(&name).is_err()
            || is_reserved(st, m, &paths::join(rel, &name)).await?
        {
            continue;
        }
        let meta = e.metadata();
        let is_dir = meta.is_dir();
        if !is_dir && meta.last_modified().is_none() {
            need_stat.push(name);
            continue;
        }
        nodes.push(Node {
            name,
            is_dir,
            size: if is_dir {
                0
            } else {
                meta.content_length() as i64
            },
            mtime: meta_mtime(meta),
            etag: if is_dir {
                None
            } else {
                Some(
                    meta.etag()
                        .map(str::to_string)
                        .unwrap_or_else(|| raw_etag(meta)),
                )
            },
            chunks: None,
            chunk_sizes: None,
        });
    }
    // Some backends (local fs) list names only; stat those concurrently.
    // Every name the backend listed, even if its stat failed below: such an
    // entry is still there and must not be treated as deleted.
    let mut listed_names: std::collections::HashSet<String> =
        nodes.iter().map(|n| n.name.clone()).collect();
    listed_names.extend(need_stat.iter().cloned());
    let stated: Vec<Option<Node>> = futures::stream::iter(need_stat)
        .map(|name| {
            let op = op.clone();
            let p = backend_path(m, &paths::join(rel, &name), false);
            async move {
                let meta = op.stat(&p).await.ok()?;
                Some(Node {
                    is_dir: meta.is_dir(),
                    size: meta.content_length() as i64,
                    mtime: meta_mtime(&meta),
                    etag: Some(
                        meta.etag()
                            .map(str::to_string)
                            .unwrap_or_else(|| raw_etag(&meta)),
                    ),
                    name,
                    chunks: None,
                    chunk_sizes: None,
                })
            }
        })
        .buffer_unordered(16)
        .collect()
        .await;
    nodes.extend(stated.into_iter().flatten());

    // Reconcile with the cache.
    let was_scanned: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM raw_scans WHERE volume_id = $1 AND dir = $2)",
    )
    .bind(m.volume_id)
    .bind(rel)
    .fetch_one(&st.db)
    .await?;
    let old: Vec<CachedRow> = sqlx::query_as(
        "SELECT name, is_dir, size, mtime, etag FROM nodes WHERE volume_id = $1 AND parent = $2",
    )
    .bind(m.volume_id)
    .bind(rel)
    .fetch_all(&st.db)
    .await?;
    let old_map: std::collections::HashMap<&str, (bool, Option<&str>)> = old
        .iter()
        .map(|(n, d, _, _, e)| (n.as_str(), (*d, e.as_deref())))
        .collect();
    // Rows the cache already holds exactly (mtime at the database's
    // microsecond precision) are not written again.
    let same: std::collections::HashSet<&str> = {
        let by_name: std::collections::HashMap<&str, _> =
            old.iter().map(|o| (o.0.as_str(), o)).collect();
        nodes
            .iter()
            .filter(|n| {
                by_name.get(n.name.as_str()).is_some_and(|o| {
                    o.1 == n.is_dir
                        && o.2 == n.size
                        && o.3.timestamp_micros() == n.mtime.timestamp_micros()
                        && o.4 == n.etag
                })
            })
            .map(|n| n.name.as_str())
            .collect()
    };
    let mut changes = Vec::new();
    for n in &nodes {
        let p = paths::join(rel, &n.name);
        match old_map.get(n.name.as_str()) {
            None => changes.push(Change::create(&p, n.is_dir)),
            Some((d, _)) if *d != n.is_dir => {
                changes.push(Change::delete(&p, *d));
                changes.push(Change::create(&p, n.is_dir));
            }
            Some((false, e)) if *e != n.etag.as_deref() => changes.push(Change::modify(&p)),
            _ => {}
        }
    }
    let gone: Vec<&CachedRow> = old
        .iter()
        .filter(|o| !listed_names.contains(o.0.as_str()))
        .collect();
    for (name, is_dir, ..) in &gone {
        let p = paths::join(rel, name);
        delete_subtree_rows(st, m.volume_id, &p).await?;
        changes.push(Change::delete(&p, *is_dir));
    }
    // Entries whose type changed: drop the old subtree first.
    for n in &nodes {
        if let Some((d, _)) = old_map.get(n.name.as_str())
            && *d
            && !n.is_dir
        {
            delete_subtree_rows(st, m.volume_id, &paths::join(rel, &n.name)).await?;
        }
    }
    let changed: Vec<Node> = nodes
        .iter()
        .filter(|n| !same.contains(n.name.as_str()))
        .cloned()
        .collect();
    upsert_raw_nodes(st, m.volume_id, rel, &changed).await?;
    sqlx::query(
        "INSERT INTO raw_scans (volume_id, dir, scanned_at) VALUES ($1, $2, now())
         ON CONFLICT (volume_id, dir) DO UPDATE SET scanned_at = now()",
    )
    .bind(m.volume_id)
    .bind(rel)
    .execute(&st.db)
    .await?;
    if was_scanned {
        journal::record_volume(st, m.volume_id, changes).await?;
    }
    lock.release().await?;
    Ok(nodes
        .into_iter()
        .filter(|n| n.is_dir)
        .map(|n| n.name)
        .collect())
}

/// Recursively scan a raw mount. Returns the number of folders scanned.
pub async fn scan_tree(st: &AppState, m: &Mount, rel: &str) -> ApiResult<usize> {
    let mut stack = vec![rel.to_string()];
    let mut count = 0;
    while let Some(dir) = stack.pop() {
        let subdirs = scan_dir(st, m, &dir).await?;
        count += 1;
        stack.extend(subdirs.into_iter().map(|s| paths::join(&dir, &s)));
    }
    Ok(count)
}

/// Put one raw entry into the cache (caller holds the volume lock). Returns
/// true if the row is new.
pub(crate) async fn cache_node(st: &AppState, m: &Mount, rel: &str, n: &Node) -> ApiResult<bool> {
    let (parent, name) = paths::split(rel).ok_or_else(|| bad("not an entry"))?;
    Ok(sqlx::query_scalar(
        "INSERT INTO nodes (volume_id, parent, name, is_dir, size, mtime, etag)
         VALUES ($1, $2, $3, $4, $5, $6, $7)
         ON CONFLICT (volume_id, parent, name) DO UPDATE
           SET is_dir = EXCLUDED.is_dir, size = EXCLUDED.size, mtime = EXCLUDED.mtime, etag = EXCLUDED.etag
         RETURNING (xmax = 0)",
    )
    .bind(m.volume_id)
    .bind(parent)
    .bind(name)
    .bind(n.is_dir)
    .bind(n.size)
    .bind(n.mtime)
    .bind(&n.etag)
    .fetch_one(&st.db)
    .await?)
}

/// Make sure a raw entry has a cache row (e.g. before sharing it). No-op for
/// hashed volumes, whose rows are the truth.
pub async fn ensure_cached(st: &AppState, m: &Mount, rel: &str) -> ApiResult<()> {
    if m.is_hashed() || rel.is_empty() {
        return Ok(());
    }
    let lock = lock_volume(st, m.volume_id).await?;
    let n = stat(st, m, rel).await?;
    cache_node(st, m, rel, &n).await?;
    lock.release().await
}

async fn upsert_raw_nodes(
    st: &AppState,
    volume_id: i64,
    parent: &str,
    nodes: &[Node],
) -> ApiResult<()> {
    if nodes.is_empty() {
        return Ok(());
    }
    let names: Vec<&str> = nodes.iter().map(|n| n.name.as_str()).collect();
    let dirs: Vec<bool> = nodes.iter().map(|n| n.is_dir).collect();
    let sizes: Vec<i64> = nodes.iter().map(|n| n.size).collect();
    let mtimes: Vec<DateTime<Utc>> = nodes.iter().map(|n| n.mtime).collect();
    let etags: Vec<Option<String>> = nodes.iter().map(|n| n.etag.clone()).collect();
    sqlx::query(
        "INSERT INTO nodes (volume_id, parent, name, is_dir, size, mtime, etag)
         SELECT $1, $2, * FROM unnest($3::text[], $4::bool[], $5::int8[], $6::timestamptz[], $7::text[])
         ON CONFLICT (volume_id, parent, name) DO UPDATE
           SET is_dir = EXCLUDED.is_dir, size = EXCLUDED.size, mtime = EXCLUDED.mtime, etag = EXCLUDED.etag",
    )
    .bind(volume_id)
    .bind(parent)
    .bind(names)
    .bind(dirs)
    .bind(sizes)
    .bind(mtimes)
    .bind(etags)
    .execute(&st.db)
    .await?;
    Ok(())
}

/// Delete a node and everything below it from `nodes` (and raw scan marks).
pub(crate) async fn delete_subtree_rows(st: &AppState, volume_id: i64, rel: &str) -> ApiResult<()> {
    let (parent, name) = paths::split(rel).ok_or_else(|| bad("cannot delete the root"))?;
    let like = format!("{}/%", like_escape(rel));
    sqlx::query(
        "DELETE FROM nodes WHERE volume_id = $1 AND ((parent = $2 AND name = $3) OR parent = $4 OR parent LIKE $5)",
    )
    .bind(volume_id)
    .bind(parent)
    .bind(name)
    .bind(rel)
    .bind(&like)
    .execute(&st.db)
    .await?;
    sqlx::query("DELETE FROM raw_scans WHERE volume_id = $1 AND (dir = $2 OR dir LIKE $3)")
        .bind(volume_id)
        .bind(rel)
        .bind(&like)
        .execute(&st.db)
        .await?;
    Ok(())
}

// ---------------------------------------------------------------- mkdir

/// Create a folder (and missing parents) in the user's tree.
pub async fn mkdir_p(st: &AppState, user_id: i64, path: &str) -> ApiResult<()> {
    if path.is_empty() {
        return Ok(());
    }
    let (m, rel) = mounts::resolve(st, user_id, path).await?;
    if rel.is_empty() {
        return Ok(()); // a mount point
    }
    mkdir_in(st, &m, &rel).await
}

/// Raw storage without real folders (S3) would store `a/b` next to a file
/// `a`, leaving a file and a folder with one name. Refuse a write or folder
/// whose path runs through a file on the backend (the node cache may not
/// know about it yet).
pub async fn check_raw_place(st: &AppState, m: &Mount, rel: &str) -> ApiResult<()> {
    if m.is_hashed() {
        return Ok(());
    }
    check_no_file_above(m, &op(st, m).await?, rel).await
}

async fn check_no_file_above(m: &Mount, op: &opendal::Operator, rel: &str) -> ApiResult<()> {
    let parts: Vec<&str> = rel.split('/').collect();
    for i in 1..parts.len() {
        let above = parts[..i].join("/");
        match op.stat(&backend_path(m, &above, false)).await {
            Ok(md) if md.is_file() => {
                return Err(conflict("a file with that name already exists"));
            }
            Ok(_) => {}
            Err(e) if e.kind() == ErrorKind::NotFound => {}
            // A filesystem's "not a directory": a file further up.
            Err(e) => match ApiError::from(e) {
                ApiError::NotFound => {}
                e => return Err(e),
            },
        }
    }
    Ok(())
}

pub async fn mkdir_in(st: &AppState, m: &Mount, rel: &str) -> ApiResult<()> {
    mkdir_if(st, m, rel, true).await.map(drop)
}

/// `mkdir_in`, saying which folders this call made (nearest the root
/// first): not those that were there, or that another writer made first.
pub async fn mkdir_made(st: &AppState, m: &Mount, rel: &str) -> ApiResult<Vec<String>> {
    mkdir_if(st, m, rel, true).await
}

/// `mkdir_in`; without `make_parent`, the folder it goes in must be there
/// (409, checked under the volume lock).
pub async fn mkdir_if(
    st: &AppState,
    m: &Mount,
    rel: &str,
    make_parent: bool,
) -> ApiResult<Vec<String>> {
    // Offline storage refuses even walking (read-only storage may be walked,
    // see below).
    st.ensure_online(m.connection_id)?;
    let lock = lock_volume(st, m.volume_id).await?;
    let (parents, names) = with_ancestors(rel);
    if !make_parent {
        parent_in(st, m, rel).await?;
    }
    // Refuse before touching anything if a path component is a file.
    let known: Vec<(String, String, bool)> = sqlx::query_as(
        "SELECT n.parent, n.name, n.is_dir
         FROM nodes n JOIN unnest($2::text[], $3::text[]) AS a(parent, name)
           ON n.parent = a.parent AND n.name = a.name
         WHERE n.volume_id = $1",
    )
    .bind(m.volume_id)
    .bind(&parents)
    .bind(&names)
    .fetch_all(&st.db)
    .await?;
    if known.iter().any(|(_, _, is_dir)| !is_dir) {
        return Err(conflict("a file with that name already exists"));
    }
    if !m.is_hashed() {
        let op = op(st, m).await?;
        check_no_file_above(m, &op, rel).await?;
        let dir = backend_path(m, rel, true);
        if op.info().capability().write {
            if has_no_folders(m) {
                // (Those above that are cached exist; `rel` is always checked.)
                let known: std::collections::HashSet<String> = known
                    .iter()
                    .map(|(parent, name, _)| paths::join(parent, name))
                    .filter(|known| known != rel)
                    .collect();
                for (parent, name) in parents.iter().zip(&names) {
                    let folder = paths::join(parent, name);
                    if !known.contains(&folder) {
                        make_folder(m, &op, &folder).await?;
                    }
                }
            } else {
                op.create_dir(&dir).await?;
            }
        } else if !op.stat(&dir).await.is_ok_and(|md| md.is_dir()) {
            // Walking existing folders (e.g. to place a mount below one) is
            // fine; creating one is not.
            return Err(ApiError::ReadOnly);
        }
    }
    let changes = cache_folders(st, m, &parents, &names).await?;
    let made = changes.iter().map(|c| c.path.clone()).collect();
    journal::record_volume(st, m.volume_id, changes).await?;
    lock.release().await?;
    Ok(made)
}

/// The parent and name of every folder on the way to `rel`, itself included.
fn with_ancestors(rel: &str) -> (Vec<String>, Vec<String>) {
    let parts: Vec<&str> = rel.split('/').collect();
    (0..parts.len())
        .map(|i| (parts[..i].join("/"), parts[i].to_string()))
        .unzip()
}

/// Rows for folders that have none yet. Returns those, for the journal.
async fn cache_folders(
    st: &AppState,
    m: &Mount,
    parents: &[String],
    names: &[String],
) -> ApiResult<Vec<Change>> {
    let created: Vec<(String, String)> = sqlx::query_as(
        "INSERT INTO nodes (volume_id, parent, name, is_dir)
         SELECT $1, * , TRUE FROM unnest($2::text[], $3::text[])
         ON CONFLICT (volume_id, parent, name) DO NOTHING RETURNING parent, name",
    )
    .bind(m.volume_id)
    .bind(parents)
    .bind(names)
    .fetch_all(&st.db)
    .await?;
    Ok(created
        .iter()
        .map(|(p, n)| Change::create(&paths::join(p, n), true))
        .collect())
}

/// Object storage has no folders, only keys: one without a marker object of
/// its own (`folder/`) is gone with its last item.
fn has_no_folders(m: &Mount) -> bool {
    m.connection_kind == "s3"
}

/// The first key of a folder on object storage: its marker if it has one
/// (that sorts first), `None` if there is no such folder.
async fn first_key(op: &opendal::Operator, dir: &str) -> ApiResult<Option<String>> {
    let mut l = op.lister_with(dir).limit(1).await?;
    Ok(l.next().await.transpose()?.map(|e| e.path().to_string()))
}

/// Make a folder on object storage, unless it is there: one that others
/// filled is left as it is.
async fn make_folder(m: &Mount, op: &opendal::Operator, rel: &str) -> ApiResult<()> {
    let dir = backend_path(m, rel, true);
    if first_key(op, &dir).await?.is_none() {
        op.create_dir(&dir).await?;
    }
    Ok(())
}

/// The new folders an upload to object storage brings along become folders
/// of their own, like `mkdir`'s (elsewhere the backend makes them, for
/// real). Nothing to do in a folder that is known already. The upload is
/// what counts: where markers can't be written, it goes on without.
/// (Caller holds the volume lock.)
async fn make_new_parents(
    st: &AppState,
    m: &Mount,
    op: &opendal::Operator,
    rel: &str,
) -> ApiResult<()> {
    let Some((parent, _)) = paths::split(rel) else {
        return Ok(());
    };
    if !has_no_folders(m) || parent.is_empty() || get_node(st, m.volume_id, parent).await?.is_some()
    {
        return Ok(());
    }
    let (parents, names) = with_ancestors(parent);
    for (above, name) in parents.iter().zip(&names) {
        if let Err(e) = make_folder(m, op, &paths::join(above, name)).await {
            tracing::warn!("volume {}: no marker for a new folder", m.volume_id);
            e.log_internal();
            return Ok(());
        }
    }
    // (In the journal at once: they stay if the upload fails after this.)
    let changes = cache_folders(st, m, &parents, &names).await?;
    journal::record_volume(st, m.volume_id, changes).await
}

// ---------------------------------------------------------------- reading

/// Stream `range` (start..end, end exclusive) of a file.
pub async fn read_stream(
    st: &AppState,
    m: &Mount,
    rel: &str,
    node: &Node,
    start: u64,
    end: u64,
) -> ApiResult<ByteStream> {
    if m.is_hashed() {
        let store = hashed_store(st, m).await?;
        let chunks = node.chunks.clone().unwrap_or_default();
        let sizes = node.chunk_sizes.clone().unwrap_or_default();
        // Only the chunks covering the range are read, one at a time (the
        // first and last sliced): never the whole file.
        let sizes: Vec<u64> = sizes.iter().map(|&s| s.max(0) as u64).collect();
        let parts = crate::range::covering(&sizes, start, end);
        // (Where offset reads don't work, a partial chunk is read whole and
        // sliced: chunks are small.)
        let ranged = m.range_read;
        let s = async_stream::try_stream! {
            for (i, r) in parts {
                let c = chunks.get(i).ok_or_else(|| io::Error::other("chunk list too short"))?;
                let h = Hash::from_slice(c).ok_or_else(|| io::Error::other("bad chunk hash"))?;
                let whole = r.start == 0 && r.end == sizes[i];
                let data = if whole {
                    store.get(&h).await
                } else if ranged {
                    store.get_range(&h, r.clone()).await
                } else {
                    store.get(&h).await.map(|b| {
                        let e = (r.end as usize).min(b.len());
                        b.slice((r.start as usize).min(e)..e)
                    })
                }.map_err(io::Error::other)?;
                if data.len() as u64 != r.end - r.start {
                    // (Damage, not a change: an internal error.)
                    Err(io::Error::other("stored chunk shorter than recorded"))?;
                }
                yield data;
            }
        };
        Ok(Box::pin(s))
    } else {
        let op = op(st, m).await?;
        if start >= end {
            return Ok(Box::pin(futures::stream::empty()));
        }
        let path = backend_path(m, rel, false);
        // Pinned to the version that was stat'ed, where the backend can: a
        // change mid-read (between chunk reads, or since an If-Range check)
        // fails the read instead of mixing two versions.
        let pin = node
            .etag
            .as_deref()
            .filter(|t| t.starts_with('"') && op.info().capability().read_with_if_match);
        let reader = |chunked: bool| {
            let mut r = op.reader_with(&path);
            if chunked {
                r = r.chunk(4 << 20);
            }
            if let Some(t) = pin {
                r = r.if_match(t);
            }
            r
        };
        if m.range_read {
            let reader = reader(true).await?;
            let s = reader.into_bytes_stream(start..end).await?;
            return Ok(Box::pin(s));
        }
        // A backend that can't read ranges: one plain, unbounded read from
        // the start (no chunking, which reads at offsets), dropping what
        // comes before the range and stopping after it. Slow for late
        // offsets, so it is logged once per connection.
        static WARNED: std::sync::LazyLock<dashmap::DashSet<i64>> =
            std::sync::LazyLock::new(dashmap::DashSet::new);
        if start > 0 && WARNED.insert(m.connection_id) {
            tracing::warn!(
                "connection {}: no range reads; ranges are read from the start",
                m.connection_id
            );
        }
        let reader = reader(false).await?;
        let s = reader.into_bytes_stream(..).await?;
        Ok(Box::pin(take_bytes(skip_bytes(s, start), end - start)))
    }
}

/// BLAKE3 of a file's full content (used to verify copies).
pub async fn content_digest(st: &AppState, m: &Mount, rel: &str) -> ApiResult<Hash> {
    let node = stat(st, m, rel).await?;
    digest_node(st, m, rel, &node).await
}

// ---------------------------------------------------------------- writing

/// Make sure blob `h` is in a hashed volume's store, writing `data` only if
/// needed. Safe against GC, which works in two steps (mark `deleting`, then
/// delete the object and the row under the row lock):
///
/// * a `blobs` row is only inserted after its object was written, so a row
///   that is not `deleting` always has its object;
/// * the row is locked while we look at it, so GC cannot delete the object in
///   between; a `deleting` row (GC crashed or is about to delete) gets its
///   object written again and the flag cleared, and GC re-checks the flag
///   under the lock before deleting anything.
pub async fn store_blob(
    st: &AppState,
    store: &HashedStore,
    volume_id: i64,
    h: &Hash,
    data: Bytes,
) -> ApiResult<()> {
    let mut tx = st.db.begin().await?;
    let row: Option<bool> = sqlx::query_scalar(
        "SELECT deleting FROM blobs WHERE volume_id = $1 AND hash = $2 FOR UPDATE",
    )
    .bind(volume_id)
    .bind(h.0.to_vec())
    .fetch_optional(&mut *tx)
    .await?;
    match row {
        Some(false) => {
            sqlx::query("UPDATE blobs SET created_at = now() WHERE volume_id = $1 AND hash = $2")
                .bind(volume_id)
                .bind(h.0.to_vec())
                .execute(&mut *tx)
                .await?;
            tx.commit().await?;
        }
        Some(true) => {
            store.put_overwrite(h, data).await?;
            sqlx::query(
                "UPDATE blobs SET deleting = FALSE, created_at = now() WHERE volume_id = $1 AND hash = $2",
            )
            .bind(volume_id)
            .bind(h.0.to_vec())
            .execute(&mut *tx)
            .await?;
            tx.commit().await?;
        }
        None => {
            tx.commit().await?;
            let size = data.len() as i64;
            store.put(h, data).await?;
            sqlx::query(
                "INSERT INTO blobs (volume_id, hash, size) VALUES ($1, $2, $3)
                 ON CONFLICT (volume_id, hash) DO UPDATE SET created_at = now(), deleting = FALSE",
            )
            .bind(volume_id)
            .bind(h.0.to_vec())
            .bind(size)
            .execute(&st.db)
            .await?;
        }
    }
    Ok(())
}

/// Refresh blobs that are about to be referenced without being re-sent (a
/// same-volume copy, chunks a user already stored). Returns the hashes that
/// are *not* safely present: missing, or being deleted by GC.
pub async fn touch_blobs(
    st: &AppState,
    volume_id: i64,
    hashes: &[Vec<u8>],
) -> ApiResult<Vec<Vec<u8>>> {
    let ok: std::collections::HashSet<Vec<u8>> = sqlx::query_scalar(
        "UPDATE blobs SET created_at = now()
         WHERE volume_id = $1 AND hash = ANY($2) AND NOT deleting RETURNING hash",
    )
    .bind(volume_id)
    .bind(hashes)
    .fetch_all(&st.db)
    .await?
    .into_iter()
    .collect();
    Ok(hashes
        .iter()
        .filter(|h| !ok.contains(*h))
        .cloned()
        .collect())
}

/// A file version's identity, the same for every read and write path:
/// hashed volumes use the content hash; raw volumes a hash of the size and
/// the backend's etag (the backend's own, or size plus mtime in nanoseconds
/// where it has none). It never depends on the request time.
///
/// Raw metadata can be too coarse to see every change (whole-second mtimes,
/// backend etags built from them). Saves from the editor therefore also send
/// the BLAKE3 of the bytes they were based on, and the server compares it
/// with the file's content under the lock (`Expect::Etag::base`).
pub fn version(node: &Node) -> String {
    version_of(node.chunks.is_some(), node.size, node.etag.as_deref())
}

/// The same for a file in a listing.
pub fn entry_version(m: &Mount, e: &Entry) -> String {
    version_of(m.is_hashed(), e.size, e.etag.as_deref())
}

pub fn version_of(hashed: bool, size: i64, etag: Option<&str>) -> String {
    match etag {
        Some(e) if hashed => e.into(),
        _ => {
            let s = format!("{size}|{}", etag.unwrap_or(""));
            blake3::hash(s.as_bytes()).to_hex()[..32].to_string()
        }
    }
}

/// HTTP ETag for a file version (content responses and writes). The `r3`
/// prefix is the serving-rules version: bump it when the way file bytes are
/// served changes, so cached responses don't revalidate into place.
pub fn etag_for(node: &Node) -> String {
    etag_of(&version(node))
}

/// `etag_for` a file whose `version` is known.
pub fn etag_of(version: &str) -> String {
    format!("\"r3-{version}\"")
}

/// Largest file whose content is compared on a conditional raw save.
pub const BASE_CHECK_MAX: i64 = 5 * 1024 * 1024;

/// What a write expects to find at the target.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Expect {
    /// Overwrite or create unconditionally (uploads, copies).
    Any,
    /// The file must exist with this ETag (as from `etag_for`) and, if
    /// `base` is given, with exactly this content (BLAKE3 of its bytes).
    Etag { etag: String, base: Option<Hash> },
    /// The file must exist with this ETag, which is all the client knows
    /// (the phone apps). Never one that can miss a change (`is_coarse`):
    /// such a file is refused each time, rather than an edit lost.
    Version(String),
    /// The file must exist, in whatever version (`If-Match: *`).
    Present,
    /// The file must not exist (`If-None-Match: *`).
    Absent,
    /// Hashed only: the file must still be this one (`nodes.id`; not another
    /// file moved or created at its path since), and at `etag` if given.
    Node { id: i64, etag: Option<String> },
}

/// How a new version of a file is written.
#[derive(Debug, Clone, Copy)]
pub struct How {
    /// The file's own date; the time of the write if none.
    pub mtime: Option<DateTime<Utc>>,
    /// Make the folder it goes in if it isn't there. Without, that is a 409
    /// (checked under the volume lock: one just deleted doesn't come back).
    pub make_parent: bool,
}

impl How {
    pub fn dated(mtime: Option<DateTime<Utc>>) -> Self {
        Self {
            mtime,
            make_parent: true,
        }
    }
}

/// Check a precondition against the current state (call under the volume
/// lock, so nothing can change between the check and the write). Metadata
/// only; raw saves also compare content (`verify_raw_base`).
pub fn check_expect(expect: &Expect, current: Option<&Node>) -> ApiResult<()> {
    if let Some(n) = current
        && n.is_dir
    {
        return Err(conflict("a folder with that name already exists"));
    }
    match (expect, current) {
        (Expect::Any, _) | (Expect::Absent, None) | (Expect::Present, Some(_)) => Ok(()),
        (Expect::Etag { etag, .. }, Some(n)) if *etag == etag_for(n) => Ok(()),
        (Expect::Version(etag), Some(n)) if *etag == etag_for(n) && !is_coarse(n) => Ok(()),
        (Expect::Node { etag: None, .. }, Some(_)) => Ok(()),
        (
            Expect::Node {
                etag: Some(etag), ..
            },
            Some(n),
        ) if *etag == etag_for(n) => Ok(()),
        (_, cur) => Err(ApiError::PreconditionFailed(cur.map(etag_for))),
    }
}

/// A raw entry whose version can miss a change: no backend etag and an
/// mtime of whole seconds at best, so a same-size rewrite within the same
/// second keeps its version. Such files are never answered with 304 and
/// their type isn't cached; saves are protected by the base-content check.
pub fn is_coarse(node: &Node) -> bool {
    if node.chunks.is_some() {
        return false;
    }
    let Some(tag) = node.etag.as_deref() else {
        return true;
    };
    let tag = tag.trim_start_matches("W/").trim_matches('"');
    let size = format!("{:x}", node.size);
    match tag.split_once('-') {
        // Ours (`raw_etag`): size, then mtime in ns; coarse when whole seconds.
        Some((s, ns)) if s == size => {
            u128::from_str_radix(ns, 16).is_ok_and(|ns| ns % 1_000_000_000 == 0)
        }
        // `mtime-size` style backend etags (nginx and friends): second resolution.
        Some((_, s)) if s == size => true,
        _ => false,
    }
}

/// BLAKE3 of a file's content, read from an already-stat'ed node.
async fn digest_node(st: &AppState, m: &Mount, rel: &str, node: &Node) -> ApiResult<Hash> {
    let mut s = read_stream(st, m, rel, node, 0, node.size as u64).await?;
    let mut h = blake3::Hasher::new();
    while let Some(b) = s.next().await {
        h.update(&b.map_err(crate::error::read_error)?);
    }
    Ok(Hash(*h.finalize().as_bytes()))
}

/// Cheap checks for a raw save, before taking the lock: the precondition
/// against metadata, and that a raw `If-Match` carries a base hash (raw
/// metadata can be too coarse to see every change, so one without is
/// refused with 428 rather than trusted). The content itself is compared
/// once, under the lock (`recheck_raw_base`). Returns the version seen.
async fn verify_raw_base(
    st: &AppState,
    m: &Mount,
    rel: &str,
    expect: &Expect,
) -> ApiResult<Option<Node>> {
    let current = current_file(st, m, rel).await?;
    check_expect(expect, current.as_ref())?;
    if let (Expect::Etag { base, .. }, Some(n)) = (expect, &current) {
        if base.is_none() {
            return Err(ApiError::PreconditionRequired(
                "saving over a file on this storage also needs X-Strata-Base-Hash",
            ));
        }
        // An edit can only be based on a file the editor could save
        // (BASE_CHECK_MAX); anything bigger has changed by definition.
        if n.size > BASE_CHECK_MAX {
            return Err(ApiError::PreconditionFailed(Some(etag_for(n))));
        }
    }
    Ok(current)
}

/// Under the lock: the version must still be the one `verify_raw_base`
/// checked, and the content still the base. Metadata alone can miss a
/// same-size rewrite within the backend's timestamp granularity (a second,
/// or a kernel tick), so the content is hashed again (at most 5 MB).
async fn recheck_raw_base(
    st: &AppState,
    m: &Mount,
    rel: &str,
    expect: &Expect,
    verified: &Option<Node>,
) -> ApiResult<()> {
    let now = current_file(st, m, rel).await?;
    check_expect(expect, now.as_ref())?;
    if matches!(expect, Expect::Any | Expect::Present) {
        return Ok(()); // over whatever is there
    }
    if let (Some(a), Some(b)) = (verified, &now) {
        let same = etag_for(a) == etag_for(b);
        if !same {
            return Err(ApiError::PreconditionFailed(Some(etag_for(b))));
        }
        if let Expect::Etag {
            base: Some(base), ..
        } = expect
            && match digest_node(st, m, rel, b).await {
                Ok(h) => h != *base,
                // It changed again while being read: not the base either.
                Err(ApiError::Conflict(_)) => true,
                Err(e) => return Err(e),
            }
        {
            return Err(ApiError::PreconditionFailed(Some(etag_for(b))));
        }
    }
    Ok(())
}

/// Lock every raw volume overlapping this one. The set is checked again
/// under the lock: a volume created (or re-pointed) onto the same folder
/// meanwhile is locked too.
async fn lock_overlapping_raw(st: &AppState, m: &Mount) -> ApiResult<VolumeLock> {
    let mut ids = overlapping_raw_volumes(st, m).await?;
    for _ in 0..3 {
        let l = lock_volumes(st, &ids).await?;
        let now = overlapping_raw_volumes(st, m).await?;
        if now.iter().all(|v| ids.contains(v)) {
            return Ok(l);
        }
        l.release().await?;
        ids = now;
    }
    Err(conflict("the storage layout kept changing; try again"))
}

/// Raw volumes whose folders overlap this one's on the same storage
/// (including this one): saving a file must lock them all, since the same
/// physical file can be reached through each.
async fn overlapping_raw_volumes(st: &AppState, m: &Mount) -> ApiResult<Vec<i64>> {
    // (volume id, connection id, base path, stored storage id, stored folder)
    type Row = (i64, i64, String, Option<String>, Option<String>);
    let rows: Vec<Row> = sqlx::query_as(
        "SELECT v.id, v.connection_id, v.base_path, c.storage_id, c.storage_folder
         FROM volumes v JOIN connections c ON c.id = v.connection_id WHERE v.mode = 'raw'",
    )
    .fetch_all(&st.db)
    .await?;
    let here = mounts::storage_root(st, m.connection_id, &m.base_path).await?;
    let mut out = vec![m.volume_id];
    let mut locs = mounts::Locations::default();
    for (id, cid, base, sid, sfolder) in rows {
        if id == m.volume_id {
            continue;
        }
        let Some(other) = locs.of(st, cid, &base, (sid, sfolder)).await? else {
            continue; // location unknown: can't reach storage, can't write
        };
        if mounts::overlaps((&here.0, &here.1), (&other.0, &other.1)) {
            out.push(id);
        }
    }
    Ok(out)
}

/// The first `n` bytes of a byte stream; it ends there, without waiting for
/// (or reading) anything after them.
fn take_bytes(
    s: impl Stream<Item = io::Result<Bytes>> + Send + 'static,
    n: u64,
) -> impl Stream<Item = io::Result<Bytes>> + Send + 'static {
    futures::stream::unfold((Box::pin(s), n), |(mut s, left)| async move {
        if left == 0 {
            return None;
        }
        let Some(item) = s.next().await else {
            // Ended before the promised length: an error, so the response
            // is aborted rather than ending cleanly short.
            return Some((
                Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "file shorter than expected",
                )),
                (s, 0),
            ));
        };
        match item {
            Ok(b) => {
                let keep = (b.len() as u64).min(left);
                Some((Ok(b.slice(..keep as usize)), (s, left - keep)))
            }
            Err(e) => Some((Err(e), (s, 0))),
        }
    })
}

/// Drop the first `n` bytes of a byte stream.
fn skip_bytes(
    s: impl Stream<Item = io::Result<Bytes>> + Send + 'static,
    n: u64,
) -> impl Stream<Item = io::Result<Bytes>> + Send + 'static {
    let mut left = n;
    s.filter_map(move |item| {
        let out = match item {
            Ok(b) if left >= b.len() as u64 => {
                left -= b.len() as u64;
                None
            }
            Ok(b) => {
                let b = b.slice(left as usize..);
                left = 0;
                Some(Ok(b))
            }
            Err(e) => Some(Err(e)),
        };
        futures::future::ready(out)
    })
}

/// Current state of a file for a precondition check (None if missing).
async fn current_file(st: &AppState, m: &Mount, rel: &str) -> ApiResult<Option<Node>> {
    if m.is_hashed() {
        return get_node(st, m.volume_id, rel).await;
    }
    match stat(st, m, rel).await {
        Ok(n) => Ok(Some(n)),
        Err(ApiError::NotFound) => Ok(None),
        Err(e) => Err(e),
    }
}

/// Point a hashed file at a list of stored chunks. Returns true if it is new.
pub async fn put_hashed_file(
    st: &AppState,
    m: &Mount,
    rel: &str,
    chunks: &[Hash],
    sizes: &[i64],
    mtime: Option<DateTime<Utc>>,
) -> ApiResult<bool> {
    Ok(
        put_hashed_file_if(st, m, rel, chunks, sizes, How::dated(mtime), &Expect::Any)
            .await?
            .0,
    )
}

/// Every chunk of a hashed file must be a stored blob of exactly the size
/// the file says, or reads of it would come up short (an upload may declare
/// any size for a hash whose blob is already stored).
async fn check_chunks_stored(
    st: &AppState,
    volume_id: i64,
    chunks: &[Hash],
    sizes: &[i64],
) -> ApiResult<()> {
    let wrong: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM unnest($2::bytea[], $3::bigint[]) AS c(hash, size)
         LEFT JOIN blobs b ON b.volume_id = $1 AND b.hash = c.hash
         WHERE b.size IS DISTINCT FROM c.size",
    )
    .bind(volume_id)
    .bind(chunks.iter().map(|c| c.0.to_vec()).collect::<Vec<_>>())
    .bind(sizes)
    .fetch_one(&st.db)
    .await?;
    if wrong > 0 {
        return Err(conflict("the chunk sizes do not match the stored chunks"));
    }
    Ok(())
}

/// `put_hashed_file` with a precondition, checked under the volume lock in
/// the same critical section as the write. Returns whether the file is new
/// and the version that was written (taken under the lock, so it is ours).
pub async fn put_hashed_file_if(
    st: &AppState,
    m: &Mount,
    rel: &str,
    chunks: &[Hash],
    sizes: &[i64],
    how: How,
    expect: &Expect,
) -> ApiResult<(bool, Node)> {
    ensure_writable(st, m).await?;
    if chunks.len() != sizes.len() {
        return Err(bad("chunk sizes do not match the chunk list"));
    }
    check_chunks_stored(st, m.volume_id, chunks, sizes).await?;
    let (parent, name) = paths::split(rel).ok_or_else(|| bad("cannot write to a mount point"))?;
    // Saving over an existing file needs no parent folders: if the file is
    // still there, so is its folder. Only plain writes and creations make
    // missing parents, and never for a write that is going to be refused.
    if how.make_parent
        && !parent.is_empty()
        && !matches!(
            expect,
            Expect::Etag { .. } | Expect::Version(_) | Expect::Present | Expect::Node { .. }
        )
    {
        mkdir_in(st, m, parent).await?;
    }
    let lock = lock_volume(st, m.volume_id).await?;
    if !how.make_parent {
        parent_in(st, m, rel).await?;
    }
    if *expect != Expect::Any {
        check_expect(expect, get_node(st, m.volume_id, rel).await?.as_ref())?;
    }
    if let Expect::Node { id, .. } = expect {
        let now: Option<i64> = sqlx::query_scalar(
            "SELECT id FROM nodes WHERE volume_id = $1 AND parent = $2 AND name = $3",
        )
        .bind(m.volume_id)
        .bind(parent)
        .bind(name)
        .fetch_optional(&st.db)
        .await?;
        if now != Some(*id) {
            return Err(conflict(
                "another file is at this path now; reload and try again",
            ));
        }
    }
    // Again under the lock (GC or another writer may have run since).
    check_chunks_stored(st, m.volume_id, chunks, sizes).await?;
    let content = manifest_hash(chunks);
    let size: i64 = sizes.iter().sum();
    let mtime = how.mtime.unwrap_or_else(Utc::now);
    let etag = content.hex()[..32].to_string();
    let mut tx = st.db.begin().await?;
    // The content this write replaces becomes a version (same transaction:
    // its blobs stay referenced throughout). Same content: no version.
    sqlx::query(
        "INSERT INTO file_versions (volume_id, node_id, size, mtime, etag, content_hash, chunks, chunk_sizes)
         SELECT volume_id, id, size, mtime, etag, content_hash, chunks, chunk_sizes FROM nodes
         WHERE volume_id = $1 AND parent = $2 AND name = $3 AND NOT is_dir AND chunks IS NOT NULL
           AND content_hash IS DISTINCT FROM $4",
    )
    .bind(m.volume_id)
    .bind(parent)
    .bind(name)
    .bind(content.0.to_vec())
    .execute(&mut *tx)
    .await?;
    let inserted: Option<bool> = sqlx::query_scalar(
        "INSERT INTO nodes (volume_id, parent, name, is_dir, size, mtime, etag, content_hash, chunks, chunk_sizes)
         VALUES ($1, $2, $3, FALSE, $4, $5, $6, $7, $8, $9)
         ON CONFLICT (volume_id, parent, name) DO UPDATE
           SET size = EXCLUDED.size, mtime = EXCLUDED.mtime, etag = EXCLUDED.etag,
               content_hash = EXCLUDED.content_hash, chunks = EXCLUDED.chunks, chunk_sizes = EXCLUDED.chunk_sizes
           WHERE NOT nodes.is_dir
         RETURNING (xmax = 0)",
    )
    .bind(m.volume_id)
    .bind(parent)
    .bind(name)
    .bind(size)
    .bind(mtime)
    .bind(&etag)
    .bind(content.0.to_vec())
    .bind(chunks.iter().map(|c| c.0.to_vec()).collect::<Vec<_>>())
    .bind(sizes)
    .fetch_optional(&mut *tx)
    .await?;
    let inserted = inserted.ok_or_else(|| conflict("a folder with that name already exists"))?;
    tx.commit().await?;
    journal::record_volume(
        st,
        m.volume_id,
        vec![if inserted {
            Change::create(rel, false)
        } else {
            Change::modify(rel)
        }],
    )
    .await?;
    lock.release().await?;
    let node = Node {
        name: name.to_string(),
        is_dir: false,
        size,
        mtime,
        etag: Some(etag),
        chunks: Some(chunks.iter().map(|c| c.0.to_vec()).collect()),
        chunk_sizes: Some(sizes.to_vec()),
    };
    Ok((inserted, node))
}

/// Content stored as blobs of a hashed volume, not in any file yet.
pub struct Stored {
    pub hashes: Vec<Hash>,
    pub sizes: Vec<i64>,
    /// BLAKE3 of all of it.
    pub whole: Hash,
}

/// Store a byte stream as blobs of hashed mount `m`. GC leaves them alone for
/// its grace period, and those of a slow stream are refreshed meanwhile.
pub async fn store_stream(st: &AppState, m: &Mount, mut input: ByteStream) -> ApiResult<Stored> {
    let store = hashed_store(st, m).await?;
    let mut chunker = StreamChunker::new();
    let mut whole = blake3::Hasher::new();
    let mut s = Stored {
        hashes: Vec::new(),
        sizes: Vec::new(),
        whole: Hash([0; 32]),
    };
    async fn put(
        st: &AppState,
        m: &Mount,
        store: &HashedStore,
        c: Vec<u8>,
        s: &mut Stored,
    ) -> ApiResult<()> {
        let h = Hash::of(&c);
        s.sizes.push(c.len() as i64);
        store_blob(st, store, m.volume_id, &h, Bytes::from(c)).await?;
        s.hashes.push(h);
        Ok(())
    }
    let often =
        std::time::Duration::from_secs((st.cfg.gc_grace_hours.max(0) as u64).saturating_mul(900));
    let mut fresh = std::time::Instant::now();
    while let Some(b) = input.next().await {
        let b = b.map_err(|e| ApiError::Internal(e.into()))?;
        whole.update(&b);
        if fresh.elapsed() >= often {
            let ids: Vec<Vec<u8>> = s.hashes.iter().map(|h| h.0.to_vec()).collect();
            touch_blobs(st, m.volume_id, &ids).await?;
            fresh = std::time::Instant::now();
        }
        for c in chunker.push(&b) {
            put(st, m, &store, c, &mut s).await?;
        }
    }
    for c in chunker.finish() {
        put(st, m, &store, c, &mut s).await?;
    }
    s.whole = Hash(*whole.finalize().as_bytes());
    Ok(s)
}

/// Write a byte stream as a file at `rel` of mount `m`. Returns the BLAKE3 of
/// what was read from the stream.
pub async fn write_stream(
    st: &AppState,
    m: &Mount,
    rel: &str,
    input: ByteStream,
    mtime: Option<DateTime<Utc>>,
) -> ApiResult<Hash> {
    Ok(
        write_stream_if(st, m, rel, input, How::dated(mtime), &Expect::Any)
            .await?
            .0,
    )
}

/// `write_stream` with a precondition. Hashed: checked under the volume lock
/// when the node is written. Raw: the volume lock is taken and the
/// precondition checked (including the base content) before any byte is
/// written, and held until the atomic close, so a refused save writes
/// nothing. Returns the stream's BLAKE3 and
/// the version written, taken under the lock (so it is never someone
/// else's later version).
///
/// Storage that can't be told a file's own date (S3) has the time of the
/// write instead.
pub async fn write_stream_if(
    st: &AppState,
    m: &Mount,
    rel: &str,
    mut input: ByteStream,
    how: How,
    expect: &Expect,
) -> ApiResult<(Hash, Node)> {
    ensure_writable(st, m).await?;
    // Refuse early (before writing anything, or creating parent folders)
    // when the precondition already fails; re-checked under the lock below.
    // Hashed: refuse early (a cheap DB lookup) before storing any blobs; the
    // authoritative check runs under the lock in `put_hashed_file_if`. Raw
    // conditional writes are checked under the lock before any byte is
    // written (below), so they need no pre-check.
    if m.is_hashed() && *expect != Expect::Any {
        check_expect(expect, get_node(st, m.volume_id, rel).await?.as_ref())?;
    }
    if m.is_hashed() {
        let s = store_stream(st, m, input).await?;
        let (_, node) = put_hashed_file_if(st, m, rel, &s.hashes, &s.sizes, how, expect).await?;
        Ok((s.whole, node))
    } else {
        let mut whole = blake3::Hasher::new();
        let op = op(st, m).await?;
        let path = backend_path(m, rel, false);
        // Conditional writes (from memory or a local file) are checked under
        // the volume lock *before* any byte is written and keep the lock
        // until the atomic close: a refused save writes nothing at all (no
        // temp files on backends that can't abort, no parent folders).
        // Plain writes (uploads, copies) lock only around the final close.
        // So is a write into a local folder that must be there: opening the
        // file would make it again.
        //
        // Except on S3, which is slow: no lock for that long. Nothing shows
        // there before the close, and what was sent is dropped if it fails
        // the checks then. (A save with its base content is small.) FTP is
        // slow too, but can't drop what was sent: a new file there takes the
        // lock before, and one replaced checks nothing, as ever.
        let late = m.connection_kind == "s3" && !matches!(expect, Expect::Etag { .. });
        let must_stay = !how.make_parent && m.connection_kind == "local";
        if late {
            check_expect(expect, current_file(st, m, rel).await?.as_ref())?;
        }
        let early = if !late && (*expect != Expect::Any || must_stay) {
            // Metadata checks run before the lock; the (up to 5 MB) content
            // comparison against the base runs once, under the lock.
            let verified = verify_raw_base(st, m, rel, expect).await?;
            let l = lock_overlapping_raw(st, m).await?;
            recheck_raw_base(st, m, rel, expect, &verified).await?;
            if !how.make_parent {
                parent_in(st, m, rel).await?;
            }
            Some(l)
        } else {
            None
        };
        check_no_file_above(m, &op, rel).await?;
        let mut w = op.writer_with(&path).chunk(8 << 20).await?;
        let mut empty = true;
        while let Some(b) = input.next().await {
            let b = match b {
                Ok(b) => b,
                Err(e) => {
                    let _ = w.abort().await;
                    return Err(ApiError::Internal(e.into()));
                }
            };
            whole.update(&b);
            empty &= b.is_empty();
            w.write(b).await?;
        }
        // (OpenDAL's FTP writer only makes a file once it has bytes: the old
        // one would stay, and look saved.)
        if empty && m.connection_kind == "ftp" {
            return Err(bad("this storage can't keep an empty file"));
        }
        // The atomic close makes the file visible: do it under the volume lock
        // so the journal entry lands in the same order as the change.
        let lock = match early {
            Some(l) => l,
            None => match lock_overlapping_raw(st, m).await {
                Ok(l) => l,
                Err(e) => {
                    let _ = w.abort().await;
                    return Err(e);
                }
            },
        };
        // Again under the lock: a file may have appeared above since, or the
        // folder gone; then the folders it goes in (S3: their markers).
        let mut place = check_no_file_above(m, &op, rel).await;
        if place.is_ok() && late {
            place = async {
                if !how.make_parent {
                    parent_in(st, m, rel).await?;
                }
                check_expect(expect, current_file(st, m, rel).await?.as_ref())
            }
            .await;
        }
        if place.is_ok() {
            place = make_new_parents(st, m, &op, rel).await;
        }
        if let Err(e) = place {
            let _ = w.abort().await;
            return Err(e);
        }
        let old = match how.mtime {
            Some(_) => stat(st, m, rel).await.ok(),
            None => None,
        };
        w.close().await?;
        if let Some(t) = how.mtime {
            set_raw_mtime(st, m, rel, t).await;
        }
        let mut node = stat(st, m, rel).await?;
        // Storage too coarse for the date to tell the two apart: the time of
        // the write does.
        if old.is_some_and(|o| version(&o) == version(&node)) {
            set_raw_mtime(st, m, rel, Utc::now()).await;
            node = stat(st, m, rel).await?;
        }
        let created = cache_node(st, m, rel, &node).await?;
        journal::record_volume(
            st,
            m.volume_id,
            vec![if created {
                Change::create(rel, false)
            } else {
                Change::modify(rel)
            }],
        )
        .await?;
        lock.release().await?;
        Ok((Hash(*whole.finalize().as_bytes()), node))
    }
}

/// Do what comes after writing a file (its date, the listing, the
/// journal) for one written before this server stopped: `node`, unless it
/// has changed since.
pub async fn note_written(
    st: &AppState,
    m: &Mount,
    rel: &str,
    node: Node,
    mtime: Option<DateTime<Utc>>,
) -> ApiResult<Node> {
    // (Hashed: its row is all of it.)
    if m.is_hashed() {
        journal::record_volume(st, m.volume_id, vec![Change::modify(rel)]).await?;
        return Ok(node);
    }
    let lock = lock_overlapping_raw(st, m).await?;
    let mut now = stat(st, m, rel).await?;
    if version(&now) != version(&node) {
        return Err(ApiError::Unavailable(
            "the file has just changed; try again".into(),
        ));
    }
    if let Some(t) = mtime
        && t.timestamp() != now.mtime.timestamp()
    {
        set_raw_mtime(st, m, rel, t).await;
        now = stat(st, m, rel).await?;
    }
    cache_node(st, m, rel, &now).await?;
    journal::record_volume(st, m.volume_id, vec![Change::modify(rel)]).await?;
    lock.release().await?;
    Ok(now)
}

/// Date the file at `rel`, unless it isn't `node` any more. Only where the
/// storage keeps dates of ours.
pub async fn set_date(
    st: &AppState,
    m: &Mount,
    rel: &str,
    node: &Node,
    t: DateTime<Utc>,
) -> ApiResult<()> {
    let changed = || ApiError::Unavailable("the file has just changed; try again".into());
    if m.is_hashed() {
        let lock = lock_volume(st, m.volume_id).await?;
        let (parent, name) = paths::split(rel).ok_or(ApiError::NotFound)?;
        let r = sqlx::query(
            "UPDATE nodes SET mtime = $4
             WHERE volume_id = $1 AND parent = $2 AND name = $3 AND NOT is_dir
               AND etag IS NOT DISTINCT FROM $5",
        )
        .bind(m.volume_id)
        .bind(parent)
        .bind(name)
        .bind(t)
        .bind(&node.etag)
        .execute(&st.db)
        .await?;
        if r.rows_affected() == 0 {
            return Err(changed());
        }
        journal::record_volume(st, m.volume_id, vec![Change::modify(rel)]).await?;
        return lock.release().await;
    }
    if m.connection_kind != "local" {
        return Err(ApiError::Forbidden);
    }
    let lock = lock_overlapping_raw(st, m).await?;
    if version(&stat(st, m, rel).await?) != version(node) {
        return Err(changed());
    }
    if node.mtime.timestamp() == t.timestamp() {
        return lock.release().await;
    }
    set_raw_mtime(st, m, rel, t).await;
    let now = stat(st, m, rel).await?;
    // (Some storage keeps it less exactly, or not so late a one: that is as
    // well as it can.)
    if version(&now) == version(node) {
        return Err(ApiError::Forbidden);
    }
    cache_node(st, m, rel, &now).await?;
    journal::record_volume(st, m.volume_id, vec![Change::modify(rel)]).await?;
    lock.release().await?;
    Ok(())
}

/// Give a file just written to a local folder its own date. (The file is
/// saved either way: if this fails, it has the time of the write.)
async fn set_raw_mtime(st: &AppState, m: &Mount, rel: &str, t: DateTime<Utc>) {
    if m.connection_kind != "local" {
        return;
    }
    // Whole milliseconds and a random rest too small to show, or another
    // file of this size and date would have this one's version.
    let ms = t.timestamp_millis();
    let rest = i64::from(rand::random::<u32>() % 999_999 + 1);
    // (Not a date the version can't hold: before 1970 or after 2262.)
    let Some(ns) = ms
        .checked_mul(1_000_000)
        .and_then(|n| n.checked_add(rest))
        .filter(|n| *n > 0)
    else {
        return;
    };
    let t = DateTime::from_timestamp_nanos(ns);
    let set = async {
        let root = crate::trash::local_root(st, m.connection_id).await?;
        let path = root.join(backend_path(m, rel, false));
        tokio::task::spawn_blocking(move || std::fs::File::open(path)?.set_modified(t.into()))
            .await
            .map_err(|e| ApiError::Internal(e.into()))?
            .map_err(io_error)
    };
    if let Err(e) = set.await {
        tracing::warn!("{rel:?} saved, but its date not set: {e}");
    }
}

// ---------------------------------------------------------------- delete

/// How a delete went.
#[derive(Debug, PartialEq, Eq)]
pub enum Deleted {
    /// Gone for good.
    Permanently,
    /// In the trash, under this id; `None` while its bookkeeping is
    /// unfinished (reconcile completes it, and only then can it be restored).
    Trashed(Option<i64>),
}

/// Delete `path` from the user's tree: to the trash when `to_trash` and the
/// mount supports it (see `trash`), otherwise for good.
pub async fn delete(st: &AppState, user_id: i64, path: &str, to_trash: bool) -> ApiResult<Deleted> {
    delete_version(st, user_id, path, to_trash, None).await
}

/// Refuse (412) unless `node` is surely version `only`, if given.
pub fn check_version(node: &Node, only: Option<&str>) -> ApiResult<()> {
    match only {
        Some(v) if v != version(node) || is_coarse(node) => {
            Err(ApiError::PreconditionFailed(Some(etag_for(node))))
        }
        _ => Ok(()),
    }
}

/// `delete`; with `only`, not unless it is still that version (checked under
/// the volume lock).
pub async fn delete_version(
    st: &AppState,
    user_id: i64,
    path: &str,
    to_trash: bool,
    only: Option<&str>,
) -> ApiResult<Deleted> {
    if path.is_empty() {
        return Err(bad("cannot delete the root folder"));
    }
    let all = mounts::user_mounts(st, user_id).await?;
    if all.iter().any(|m| m.path == path) {
        return Err(bad("this is a mount point; remove the mount instead"));
    }
    if all
        .iter()
        .any(|m| !m.path.is_empty() && paths::strip_prefix(&m.path, path).is_some())
    {
        return Err(conflict(
            "this folder contains mount points; remove them first",
        ));
    }
    let (m, rel) = mounts::resolve(st, user_id, path).await?;
    if holds_connection(st, &m, &rel).await? {
        return Err(holds_connection_error());
    }
    if to_trash && crate::trash::enabled(st) && crate::trash::supports_trash(&m) {
        return crate::trash::trash(st, user_id, path, &m, &rel, only)
            .await
            .map(Deleted::Trashed);
    }
    delete_in_if(st, &m, &rel, only).await?;
    Ok(Deleted::Permanently)
}

pub async fn delete_in(st: &AppState, m: &Mount, rel: &str) -> ApiResult<()> {
    delete_in_if(st, m, rel, None).await
}

async fn delete_in_if(st: &AppState, m: &Mount, rel: &str, only: Option<&str>) -> ApiResult<()> {
    ensure_writable(st, m).await?;
    let lock = lock_volume(st, m.volume_id).await?;
    let node = stat(st, m, rel).await?;
    check_version(&node, only)?;
    delete_locked(st, m, rel, &node).await?;
    lock.release().await
}

/// Delete a file only if it still has the size and etag of `expected`
/// (checked under the volume lock). Returns false if it changed.
pub async fn delete_if_unchanged(
    st: &AppState,
    m: &Mount,
    rel: &str,
    expected: &Node,
) -> ApiResult<bool> {
    ensure_writable(st, m).await?;
    let lock = lock_volume(st, m.volume_id).await?;
    let same = |now: &Node| (now.size, &now.etag) == (expected.size, &expected.etag);
    let mut now = stat(st, m, rel).await?;
    if !same(&now) {
        return Ok(false);
    }
    let mut kept = true;
    if has_no_folders(m) && !m.is_hashed() {
        // Writing the parent's marker takes a while: look again after it, so
        // the delete follows the check directly.
        kept = keep_parent(m, &op(st, m).await?, rel).await;
        now = stat(st, m, rel).await?;
        if !same(&now) {
            return Ok(false);
        }
    }
    delete_kept(st, m, rel, &now, kept).await?;
    lock.release().await?;
    Ok(true)
}

/// Object storage drops a folder with its last item: give the parent of what
/// is about to go a marker. Before the delete, so a crash in between can't
/// lose the folder. The volume's own folder counts too: a mount of a folder
/// above shows it. Returns false when it couldn't be done: that never stops
/// a delete (a full bucket refuses the marker), it is tried again after.
async fn keep_parent(m: &Mount, op: &opendal::Operator, rel: &str) -> bool {
    let Some((parent, _)) = paths::split(rel) else {
        return true;
    };
    if !has_no_folders(m) || (parent.is_empty() && m.base_path.is_empty()) {
        return true;
    }
    let dir = backend_path(m, parent, true);
    let marked = async {
        if first_key(op, &dir).await?.as_deref() != Some(dir.as_str()) {
            op.create_dir(&dir).await?;
        }
        Ok::<_, ApiError>(())
    };
    match marked.await {
        Ok(()) => true,
        Err(e) => {
            tracing::warn!("volume {}: no marker for a folder", m.volume_id);
            e.log_internal();
            false
        }
    }
}

async fn delete_locked(st: &AppState, m: &Mount, rel: &str, node: &Node) -> ApiResult<()> {
    let kept = m.is_hashed() || keep_parent(m, &op(st, m).await?, rel).await;
    delete_kept(st, m, rel, node, kept).await
}

/// `delete_locked` after `keep_parent`, with its answer.
async fn delete_kept(
    st: &AppState,
    m: &Mount,
    rel: &str,
    node: &Node,
    kept: bool,
) -> ApiResult<()> {
    if !m.is_hashed() {
        let op = op(st, m).await?;
        if node.is_dir {
            op.delete_with(&backend_path(m, rel, true))
                .recursive(true)
                .await?;
        } else {
            op.delete(&backend_path(m, rel, false)).await?;
        }
        if !kept {
            keep_parent(m, &op, rel).await;
        }
    }
    // Hashed blobs are reclaimed later by GC.
    delete_subtree_rows(st, m.volume_id, rel).await?;
    journal::record_volume(st, m.volume_id, vec![Change::delete(rel, node.is_dir)]).await
}

// ---------------------------------------------------------------- move / copy

/// Move (or rename) `from` to `to` in the user's tree.
///
/// * a mount point: the mount itself moves, no data is touched;
/// * inside one volume: a DB update (hashed) or a backend rename (raw);
/// * across volumes: each file is copied, verified, then deleted; folders are
///   removed only once empty, so nothing is lost if an entry cannot be copied.
pub async fn move_path(st: &AppState, user_id: i64, from: &str, to: &str) -> ApiResult<()> {
    check_move_target(from, to)?;
    let all = mounts::user_mounts(st, user_id).await?;
    if all.iter().any(|m| m.path == to) {
        return Err(conflict("something is mounted at the destination"));
    }
    let (dm, drel) = mounts::resolve(st, user_id, to).await?;
    if stat(st, &dm, &drel).await.is_ok() {
        return Err(conflict("destination already exists"));
    }
    let is_mount_point = all.iter().any(|m| m.path == from);
    let source = if is_mount_point {
        None
    } else {
        let (sm, srel) = mounts::resolve(st, user_id, from).await?;
        let node = stat(st, &sm, &srel).await?;
        check_not_into_itself(&sm, &srel, &dm, &drel)?;
        if holds_connection(st, &sm, &srel).await? {
            return Err(holds_connection_error());
        }
        // A move out of a read-only folder would copy everything and then
        // fail to remove the source, leaving a full duplicate behind.
        ensure_writable(st, &sm).await?;
        ensure_writable(st, &dm).await?;
        Some((sm, srel, node))
    };
    // Only now, with every check passed, create the destination's parents.
    let (to_parent, _) = paths::split(to).unwrap();
    mkdir_p(st, user_id, to_parent).await?;
    let (dm, drel) = mounts::resolve(st, user_id, to).await?;
    let mut left = 0;
    if let Some((sm, srel, node)) = source {
        if sm.volume_id == dm.volume_id {
            move_within(st, &sm, &srel, &drel, node.is_dir).await?;
        } else {
            left = move_tree(st, &sm, &srel, &dm, &drel, node.is_dir).await?;
        }
    }
    // Mount points at or below `from` move along.
    shift_mounts(st, user_id, from, to).await?;
    if is_mount_point {
        journal::record_user(st, user_id, vec![Change::moved(from, to, true)]).await?;
    }
    if left > 0 {
        return Err(conflict(format!(
            "{left} item(s) could not be moved and are still in the source folder"
        )));
    }
    Ok(())
}

/// Entries of a folder (rescanning raw folders first).
async fn children(st: &AppState, m: &Mount, rel: &str) -> ApiResult<Vec<Node>> {
    if !m.is_hashed() {
        scan_dir(st, m, rel).await?;
    }
    Ok(sqlx::query_as(
        "SELECT name, is_dir, size, mtime, etag, chunks, chunk_sizes FROM nodes
         WHERE volume_id = $1 AND parent = $2",
    )
    .bind(m.volume_id)
    .bind(rel)
    .fetch_all(&st.db)
    .await?)
}

/// Is a folder empty on its storage (backend for raw, tree for hashed)?
async fn is_empty_dir(st: &AppState, m: &Mount, rel: &str) -> ApiResult<bool> {
    if m.is_hashed() {
        return Ok(children(st, m, rel).await?.is_empty());
    }
    let dir = backend_path(m, rel, true);
    let entries = op(st, m).await?.list(&dir).await?;
    let me = dir.trim_start_matches('/');
    Ok(entries
        .iter()
        .all(|e| e.path().trim_start_matches('/') == me))
}

/// Delete the folder at `path` for good, only while nothing is in it:
/// checked under the volume lock, against the storage itself, and the
/// delete itself never takes anything inside (a folder written into
/// meanwhile stays). 409 when it isn't empty.
pub async fn delete_empty_dir(st: &AppState, user_id: i64, path: &str) -> ApiResult<()> {
    let all = mounts::user_mounts(st, user_id).await?;
    if path.is_empty() || all.iter().any(|m| m.path == path) {
        return Err(bad("the root and mount points can't be deleted this way"));
    }
    if all
        .iter()
        .any(|m| !m.path.is_empty() && paths::strip_prefix(&m.path, path).is_some())
    {
        return Err(conflict("the folder isn't empty"));
    }
    let (m, rel) = mounts::resolve(st, user_id, path).await?;
    ensure_writable(st, &m).await?;
    if !stat(st, &m, &rel).await?.is_dir {
        return Err(bad("not a folder"));
    }
    if !remove_empty_dir(st, &m, &rel).await? {
        return Err(conflict("the folder isn't empty"));
    }
    Ok(())
}

/// Remove a folder if it is (still) empty, checked under the volume lock.
/// On object stores the folder may already be gone (it only existed through
/// its contents). Returns false if something appeared in it meanwhile.
async fn remove_empty_dir(st: &AppState, m: &Mount, rel: &str) -> ApiResult<bool> {
    let lock = lock_volume(st, m.volume_id).await?;
    let has_rows: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM nodes WHERE volume_id = $1 AND parent = $2)",
    )
    .bind(m.volume_id)
    .bind(rel)
    .fetch_one(&st.db)
    .await?;
    if has_rows {
        return Ok(false);
    }
    if !m.is_hashed() {
        let op = op(st, m).await?;
        // (Checked after the parent's marker is written, right before the
        // delete. A parent that now has a marker is fine either way.)
        let kept = keep_parent(m, &op, rel).await;
        if !is_empty_dir(st, m, rel).await? {
            return Ok(false);
        }
        match op.delete(&backend_path(m, rel, true)).await {
            Ok(()) => {}
            Err(e) if e.kind() == ErrorKind::NotFound => {}
            Err(e) => return Err(e.into()),
        }
        if !kept {
            keep_parent(m, &op, rel).await;
        }
    }
    let (parent, name) = paths::split(rel).ok_or_else(|| bad("cannot delete the root"))?;
    sqlx::query("DELETE FROM nodes WHERE volume_id = $1 AND parent = $2 AND name = $3 AND is_dir")
        .bind(m.volume_id)
        .bind(parent)
        .bind(name)
        .execute(&st.db)
        .await?;
    sqlx::query("DELETE FROM raw_scans WHERE volume_id = $1 AND dir = $2")
        .bind(m.volume_id)
        .bind(rel)
        .execute(&st.db)
        .await?;
    journal::record_volume(st, m.volume_id, vec![Change::delete(rel, true)]).await?;
    lock.release().await?;
    Ok(true)
}

/// Move across volumes. Returns how many entries had to stay behind.
async fn move_tree(
    st: &AppState,
    sm: &Mount,
    srel: &str,
    dm: &Mount,
    drel: &str,
    is_dir: bool,
) -> ApiResult<usize> {
    if !is_dir {
        let before = stat(st, sm, srel).await?;
        copy_tree(st, sm, srel, dm, drel, false).await?; // verified copy
        crate::favorites::carry(st, (sm, srel), (dm, drel)).await?;
        // Delete only the version we copied; an edit made meanwhile is kept.
        return Ok(if delete_if_unchanged(st, sm, srel, &before).await? {
            0
        } else {
            1
        });
    }
    mkdir_in(st, dm, drel).await?;
    crate::favorites::carry(st, (sm, srel), (dm, drel)).await?;
    let mut left = 0;
    for c in children(st, sm, srel).await? {
        let s = paths::join(srel, &c.name);
        let d = paths::join(drel, &c.name);
        left += Box::pin(move_tree(st, sm, &s, dm, &d, c.is_dir)).await?;
    }
    if left > 0 || !remove_empty_dir(st, sm, srel).await? {
        left += 1; // entries we could not list or move (e.g. invalid names)
    }
    Ok(left)
}

fn check_move_target(from: &str, to: &str) -> ApiResult<()> {
    if from.is_empty() || to.is_empty() {
        return Err(bad("cannot move the root folder"));
    }
    if from == to {
        return Err(bad("source and destination are the same"));
    }
    if paths::strip_prefix(to, from).is_some() {
        return Err(bad("cannot move a folder into itself"));
    }
    Ok(())
}

/// The user-path check is not enough: two mounts may show the same volume, or
/// overlapping folders of one connection (raw). Compare storage locations too.
fn check_not_into_itself(sm: &Mount, srel: &str, dm: &Mount, drel: &str) -> ApiResult<()> {
    if contains(sm, srel, dm, drel) {
        return Err(bad("cannot move or copy a folder into itself"));
    }
    Ok(())
}

/// Whether `drel` of `dm` is `srel` of `sm` or inside it, in storage (two
/// mounts can show the same volume, or overlapping folders of one raw
/// connection).
pub fn contains(sm: &Mount, srel: &str, dm: &Mount, drel: &str) -> bool {
    let same_volume = sm.volume_id == dm.volume_id && paths::strip_prefix(drel, srel).is_some();
    let overlapping_raw = !sm.is_hashed()
        && !dm.is_hashed()
        && sm.connection_id == dm.connection_id
        && paths::strip_prefix(
            &paths::join(&dm.base_path, drel),
            &paths::join(&sm.base_path, srel),
        )
        .is_some();
    same_volume || overlapping_raw
}

async fn shift_mounts(st: &AppState, user_id: i64, from: &str, to: &str) -> ApiResult<()> {
    let all = mounts::user_mounts(st, user_id).await?;
    let mut changed = false;
    for m in all.iter().filter(|m| !m.path.is_empty()) {
        if let Some(rest) = paths::strip_prefix(&m.path, from) {
            let np = paths::join(to, rest);
            let (pp, name) = paths::split(&np).unwrap();
            sqlx::query("UPDATE mounts SET path = $2, parent_path = $3, name = $4 WHERE id = $1")
                .bind(m.id)
                .bind(&np)
                .bind(pp)
                .bind(name)
                .execute(&st.db)
                .await?;
            changed = true;
        }
    }
    if changed {
        mounts::invalidate(st, user_id);
    }
    Ok(())
}

async fn move_within(
    st: &AppState,
    m: &Mount,
    from: &str,
    to: &str,
    is_dir: bool,
) -> ApiResult<()> {
    let local_dir = if !m.is_hashed() && m.connection_kind == "local" {
        st.connection_config(m.connection_id)
            .await?
            .local_dir(&st.cfg.local_base)?
    } else {
        None
    };
    let op = if m.is_hashed() {
        None
    } else {
        Some(op(st, m).await?)
    };
    let native_rename = local_dir.is_some()
        || (!is_dir && op.as_ref().is_some_and(|o| o.info().capability().rename));
    if !m.is_hashed() && !native_rename {
        // No native rename (e.g. S3): copy then delete, still in one volume.
        let left = move_tree(st, m, from, m, to, is_dir).await?;
        if left > 0 {
            return Err(conflict(format!(
                "{left} item(s) could not be moved and are still in the source folder"
            )));
        }
        return Ok(());
    }
    // Backend rename, cache update and journal entry under one volume lock.
    let lock = lock_volume(st, m.volume_id).await?;
    // The destination was free when the move started; make sure it still is.
    if stat(st, m, to).await.is_ok() {
        return Err(conflict("destination already exists"));
    }
    if !m.is_hashed() {
        if let Some(root) = local_dir {
            // Local folders: a real rename(2), also for directories.
            let a = root.join(paths::join(&m.base_path, from));
            let b = root.join(paths::join(&m.base_path, to));
            if let Some(p) = b.parent() {
                tokio::fs::create_dir_all(p).await.map_err(io_error)?;
            }
            tokio::fs::rename(&a, &b).await.map_err(io_error)?;
        } else if let Some(op) = &op {
            op.rename(&backend_path(m, from, false), &backend_path(m, to, false))
                .await?;
        }
    }
    let (op_, on) = paths::split(from).unwrap();
    let (np, nn) = paths::split(to).unwrap();
    let mut tx = st.db.begin().await?;
    sqlx::query("UPDATE nodes SET parent = $4, name = $5 WHERE volume_id = $1 AND parent = $2 AND name = $3")
        .bind(m.volume_id)
        .bind(op_)
        .bind(on)
        .bind(np)
        .bind(nn)
        .execute(&mut *tx)
        .await?;
    if is_dir {
        let like = format!("{}/%", like_escape(from));
        sqlx::query(
            "UPDATE nodes SET parent = $3 || substr(parent, length($2) + 1)
             WHERE volume_id = $1 AND (parent = $2 OR parent LIKE $4)",
        )
        .bind(m.volume_id)
        .bind(from)
        .bind(to)
        .bind(&like)
        .execute(&mut *tx)
        .await?;
        sqlx::query("DELETE FROM raw_scans WHERE volume_id = $1 AND (dir = $2 OR dir LIKE $3)")
            .bind(m.volume_id)
            .bind(from)
            .bind(&like)
            .execute(&mut *tx)
            .await?;
    }
    tx.commit().await?;
    if !m.is_hashed() {
        // The source may not have been cached; make sure the destination is,
        // and have both parent folders re-listed next time.
        let n = stat(st, m, to).await?;
        cache_node(st, m, to, &n).await?;
        let parents = [op_.to_string(), np.to_string()];
        sqlx::query("DELETE FROM raw_scans WHERE volume_id = $1 AND dir = ANY($2)")
            .bind(m.volume_id)
            .bind(&parents[..])
            .execute(&st.db)
            .await?;
    }
    journal::record_volume(st, m.volume_id, vec![Change::moved(from, to, is_dir)]).await?;
    lock.release().await
}

/// Copy a file or folder tree between (or within) volumes, verifying every
/// file. Files keep their dates.
pub async fn copy_tree(
    st: &AppState,
    sm: &Mount,
    srel: &str,
    dm: &Mount,
    drel: &str,
    is_dir: bool,
) -> ApiResult<()> {
    if !is_dir {
        let node = stat(st, sm, srel).await?;
        let input = read_stream(st, sm, srel, &node, 0, node.size as u64).await?;
        let src_hash = write_stream(st, dm, drel, input, Some(node.mtime)).await?;
        let dst_hash = content_digest(st, dm, drel).await?;
        if src_hash != dst_hash {
            let _ = delete_in(st, dm, drel).await;
            return Err(ApiError::Internal(anyhow::anyhow!(
                "verification failed copying {srel}"
            )));
        }
        return Ok(());
    }
    mkdir_in(st, dm, drel).await?;
    let children: Vec<Node> = if sm.is_hashed() {
        sqlx::query_as(
            "SELECT name, is_dir, size, mtime, etag, chunks, chunk_sizes FROM nodes WHERE volume_id = $1 AND parent = $2",
        )
        .bind(sm.volume_id)
        .bind(srel)
        .fetch_all(&st.db)
        .await?
    } else {
        scan_dir(st, sm, srel).await?;
        sqlx::query_as(
            "SELECT name, is_dir, size, mtime, etag, chunks, chunk_sizes FROM nodes WHERE volume_id = $1 AND parent = $2",
        )
        .bind(sm.volume_id)
        .bind(srel)
        .fetch_all(&st.db)
        .await?
    };
    for c in children {
        let s = paths::join(srel, &c.name);
        let d = paths::join(drel, &c.name);
        Box::pin(copy_tree(st, sm, &s, dm, &d, c.is_dir)).await?;
    }
    Ok(())
}

/// Copy `from` to `to` in the user's tree.
pub async fn copy_path(st: &AppState, user_id: i64, from: &str, to: &str) -> ApiResult<()> {
    check_move_target(from, to)?;
    let (sm, srel) = mounts::resolve(st, user_id, from).await?;
    let (dm, drel) = mounts::resolve(st, user_id, to).await?;
    if drel.is_empty() || stat(st, &dm, &drel).await.is_ok() {
        return Err(conflict("destination already exists"));
    }
    check_not_into_itself(&sm, &srel, &dm, &drel)?;
    // Refuse before a partial copy into read-only storage.
    ensure_writable(st, &dm).await?;
    let node = stat(st, &sm, &srel).await?;
    let (to_parent, _) = paths::split(to).unwrap();
    mkdir_p(st, user_id, to_parent).await?;
    if sm.is_hashed()
        && sm.volume_id == dm.volume_id
        && !node.is_dir
        && touch_blobs(st, sm.volume_id, node.chunks.as_deref().unwrap_or_default())
            .await?
            .is_empty()
    {
        // Same store: share the blobs (refreshed above, so GC keeps them).
        let chunks: Vec<Hash> = node
            .chunks
            .unwrap_or_default()
            .iter()
            .filter_map(|c| Hash::from_slice(c))
            .collect();
        put_hashed_file(
            st,
            &dm,
            &drel,
            &chunks,
            &node.chunk_sizes.unwrap_or_default(),
            Some(node.mtime),
        )
        .await?;
        return Ok(());
    }
    copy_tree(st, &sm, &srel, &dm, &drel, node.is_dir).await
}

// ---------------------------------------------------------------- search

#[derive(Serialize, sqlx::FromRow, utoipa::ToSchema)]
pub struct SearchHit {
    pub path: String,
    pub name: String,
    pub is_dir: bool,
    pub size: i64,
    pub mtime: DateTime<Utc>,
}

pub async fn search(st: &AppState, user_id: i64, q: &str, limit: i64) -> ApiResult<Vec<SearchHit>> {
    let pattern = format!("%{}%", like_escape(q));
    let hits: Vec<SearchHit> = sqlx::query_as(
        "SELECT CASE WHEN m.path = '' THEN '' ELSE m.path || '/' END
                || CASE WHEN n.parent = '' THEN '' ELSE n.parent || '/' END || n.name AS path,
                n.name, n.is_dir, n.size, n.mtime
         FROM nodes n JOIN mounts m ON m.volume_id = n.volume_id
         WHERE m.owner_id = $1 AND n.name ILIKE $2
           AND (m.path || '/' || n.parent || '/' || n.name) !~ $5
         ORDER BY similarity(n.name, $3) DESC, n.name
         LIMIT $4",
    )
    .bind(user_id)
    .bind(&pattern)
    .bind(q)
    .bind(limit)
    .bind(crate::conflicts::STAGED_PART)
    .fetch_all(&st.db)
    .await?;
    Ok(hits)
}

#[cfg(test)]
mod skip_tests {
    use super::*;

    #[tokio::test]
    async fn take_bytes_stops_exactly() {
        let parts = || {
            futures::stream::iter(
                ["abc", "", "defg", "h"].map(|s| Ok::<_, io::Error>(Bytes::from(s))),
            )
        };
        for n in 0..=8u64 {
            let got: Vec<u8> = take_bytes(parts(), n)
                .map(|b| b.unwrap().to_vec())
                .concat()
                .await;
            assert_eq!(got, &b"abcdefgh"[..n as usize], "take {n}");
        }
        // a stream shorter than promised ends in an error, not quietly
        let items: Vec<_> = take_bytes(parts(), 9).collect().await;
        let last = items.last().unwrap().as_ref().unwrap_err();
        assert_eq!(last.kind(), io::ErrorKind::UnexpectedEof);
        let got: Vec<u8> = take_bytes(skip_bytes(parts(), 2), 4)
            .map(|b| b.unwrap().to_vec())
            .concat()
            .await;
        assert_eq!(got, b"cdef");
    }

    #[tokio::test]
    async fn skip_bytes_drops_exactly_the_prefix() {
        let parts = || {
            futures::stream::iter(
                ["abc", "", "defg", "h"].map(|s| Ok::<_, io::Error>(Bytes::from(s))),
            )
        };
        for n in 0..=9u64 {
            let got: Vec<u8> = skip_bytes(parts(), n)
                .map(|b| b.unwrap().to_vec())
                .concat()
                .await;
            assert_eq!(got, &b"abcdefgh"[(n as usize).min(8)..], "skip {n}");
        }
    }
}
