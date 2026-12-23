//! History the storage keeps itself, for files on raw mounts (task 061):
//! read-only snapshots of local folders (btrfs with snapper or plain
//! snapshot folders under `.snapshots`, ZFS under `.zfs/snapshot`) and the
//! object versions of a versioned S3 bucket.
//!
//! Strata only reads them here: it lists a file's earlier contents, serves
//! them and copies one back through the normal write path. Taking snapshots
//! is a later task (064); a new kind of storage adds a `Source` arm.

use std::io;
use std::os::unix::fs::MetadataExt;
use std::path::{Component, Path, PathBuf};

use chrono::{DateTime, NaiveDateTime, Utc};
use futures::StreamExt;
use tokio::io::{AsyncReadExt, AsyncSeekExt};

use crate::error::{ApiError, ApiResult};
use crate::mounts::Mount;
use crate::state::AppState;
use crate::vfs::{self, ByteStream, Node};

/// Where an earlier version comes from (shown as its label).
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, utoipa::ToSchema)]
#[serde(rename_all = "lowercase")]
pub enum Source {
    /// Kept by Strata (hashed mounts, `file_versions`).
    Strata,
    /// A snapshot of the local folder (btrfs, ZFS).
    Snapshot,
    /// An object version of a versioned S3 bucket.
    S3,
}

/// An earlier version that the storage keeps.
#[derive(Debug, Clone)]
pub struct NativeVersion {
    /// `snap:<snapshot name>` or `s3:<version id>`.
    pub id: String,
    pub source: Source,
    /// The snapshot's name (none for S3 versions).
    pub label: Option<String>,
    pub size: i64,
    pub mtime: DateTime<Utc>,
    /// When the snapshot was taken, or this object version replaced.
    pub taken: DateTime<Utc>,
    /// The backend's ETag (S3), else none.
    pub etag: Option<String>,
    at: Place,
}

/// Where a version's bytes are.
#[derive(Debug, Clone)]
enum Place {
    File(PathBuf),
    S3 { key: String, version: String },
}

/// At most this many snapshots are looked at per snapshot folder, and this
/// many versions listed, newest first.
const MAX_SNAPSHOTS: usize = 1000;
const MAX_VERSIONS: usize = 500;

impl NativeVersion {
    /// The version as a node, for serving (its own etag: never the current
    /// file's).
    pub fn node(&self, name: &str) -> Node {
        Node {
            name: name.to_string(),
            is_dir: false,
            size: self.size,
            mtime: self.mtime,
            etag: Some(self.etag.clone().unwrap_or_else(|| {
                format!(
                    "{:x}-{:x}",
                    self.size,
                    self.mtime.timestamp_nanos_opt().unwrap_or(0)
                )
            })),
            chunks: None,
            chunk_sizes: None,
        }
    }

    /// Its bytes `start..end`.
    pub async fn read(
        &self,
        st: &AppState,
        m: &Mount,
        start: u64,
        end: u64,
    ) -> ApiResult<ByteStream> {
        match &self.at {
            Place::File(p) => {
                let mut f = tokio::fs::File::open(p)
                    .await
                    .map_err(crate::error::read_error)?;
                f.seek(io::SeekFrom::Start(start))
                    .await
                    .map_err(crate::error::read_error)?;
                let s = tokio_util::io::ReaderStream::new(f.take(end.saturating_sub(start)));
                Ok(Box::pin(s))
            }
            Place::S3 { key, version } => {
                let op = st.operator(m.connection_id).await?;
                let r = op.reader_with(key).version(version).chunk(4 << 20).await?;
                let s = r.into_bytes_stream(start..end).await?;
                Ok(Box::pin(s))
            }
        }
    }
}

/// The earlier versions the storage keeps of the file at `rel` (a raw
/// mount), newest first, without those whose size and date match the
/// current file or a newer version, and who keeps them. `None`: this
/// storage keeps none.
pub async fn list(
    st: &AppState,
    m: &Mount,
    rel: &str,
    current: &Node,
) -> ApiResult<Option<(Source, Vec<NativeVersion>)>> {
    if m.is_hashed() {
        return Ok(None);
    }
    let (source, all) = match m.connection_kind.as_str() {
        "local" => {
            let file = local_file(st, m, rel).await?;
            let all = tokio::task::spawn_blocking(move || local_versions(&file))
                .await
                .map_err(|e| ApiError::Internal(e.into()))?;
            (Source::Snapshot, all)
        }
        "s3" => (Source::S3, s3_versions(st, m, rel).await?),
        _ => return Ok(None),
    };
    let Some(mut all) = all else {
        return Ok(None);
    };
    all.sort_by(|a, b| b.taken.cmp(&a.taken).then_with(|| b.id.cmp(&a.id)));
    let mut seen = std::collections::HashSet::new();
    seen.insert((current.size, current.mtime.timestamp()));
    let mut ids = std::collections::HashSet::new();
    let kept = all
        .into_iter()
        // (One per id: the same snapshot name in two folders counts once.)
        .filter(|v| ids.insert(v.id.clone()))
        .filter(|v| v.source == Source::S3 || seen.insert((v.size, v.mtime.timestamp())))
        .take(MAX_VERSIONS)
        .collect();
    Ok(Some((source, kept)))
}

/// One of `list`'s versions, by id (404 if it isn't one of them).
pub async fn find(
    st: &AppState,
    m: &Mount,
    rel: &str,
    current: &Node,
    id: &str,
) -> ApiResult<NativeVersion> {
    list(st, m, rel, current)
        .await?
        .into_iter()
        .flat_map(|(_, v)| v)
        .find(|v| v.id == id)
        .ok_or(ApiError::NotFound)
}

// ---------------------------------------------------------------- local

/// The file's path on this machine.
async fn local_file(st: &AppState, m: &Mount, rel: &str) -> ApiResult<PathBuf> {
    let root = crate::trash::local_root(st, m.connection_id).await?;
    let mut p = root;
    for part in vfs::backend_path(m, rel, false)
        .split('/')
        .filter(|s| !s.is_empty())
    {
        p.push(part);
    }
    Ok(p)
}

/// A folder holding one folder per snapshot of `base`, and the file's path
/// inside each.
struct Set {
    dir: PathBuf,
    inner: PathBuf,
}

/// Snapshot folders that cover `file`: `.zfs/snapshot` or `.snapshots` in
/// the file's folder or one above it, on the same filesystem (a btrfs
/// subvolume or ZFS dataset ends where the device changes).
fn sets(file: &Path) -> Vec<Set> {
    let Ok(file) = file.canonicalize() else {
        return Vec::new();
    };
    let Ok(dev) = std::fs::metadata(&file).map(|m| m.dev()) else {
        return Vec::new();
    };
    let mut found = Vec::new();
    let mut dir = file.parent();
    while let Some(d) = dir {
        if std::fs::metadata(d).map(|m| m.dev()).ok() != Some(dev) {
            break;
        }
        let Ok(inner) = file.strip_prefix(d) else {
            break;
        };
        for sub in [".zfs/snapshot", ".snapshots"] {
            let s = d.join(sub);
            if s.is_dir() {
                found.push(Set {
                    dir: s,
                    inner: inner.to_path_buf(),
                });
            }
        }
        dir = d.parent();
    }
    found
}

fn local_versions(file: &Path) -> Option<Vec<NativeVersion>> {
    let sets = sets(file);
    if sets.is_empty() {
        return None;
    }
    let mut out = Vec::new();
    for set in sets {
        let Ok(rd) = std::fs::read_dir(&set.dir) else {
            continue;
        };
        for e in rd.flatten().take(MAX_SNAPSHOTS) {
            let Some(name) = e.file_name().to_str().map(str::to_string) else {
                continue;
            };
            if let Some(v) = snapshot_version(&set, &name) {
                out.push(v);
            }
        }
    }
    Some(out)
}

/// The file in snapshot `name` of `set`, if it is there as a regular file
/// inside that snapshot (a link that leads out of it counts as none).
fn snapshot_version(set: &Set, name: &str) -> Option<NativeVersion> {
    if Path::new(name).components().count() != 1
        || !matches!(
            Path::new(name).components().next(),
            Some(Component::Normal(_))
        )
    {
        return None;
    }
    let entry = set.dir.join(name);
    // snapper keeps the tree in `<n>/snapshot`, next to `<n>/info.xml`.
    let snapper = entry.join("snapshot");
    let (root, taken) = if snapper.is_dir() {
        let taken = snapper_date(&entry.join("info.xml"));
        (snapper, taken)
    } else {
        (entry, None)
    };
    let root = root.canonicalize().ok()?;
    let file = root.join(&set.inner).canonicalize().ok()?;
    if !file.starts_with(&root) {
        return None;
    }
    let md = std::fs::metadata(&file).ok()?;
    if !md.is_file() {
        return None;
    }
    let mtime = DateTime::from_timestamp(md.mtime(), md.mtime_nsec() as u32)?;
    let taken = taken.or_else(|| {
        let t = std::fs::metadata(&root).ok()?.modified().ok()?;
        Some(DateTime::<Utc>::from(t))
    })?;
    Some(NativeVersion {
        id: format!("snap:{name}"),
        source: Source::Snapshot,
        label: Some(name.to_string()),
        size: md.len() as i64,
        mtime,
        taken,
        etag: None,
        at: Place::File(file),
    })
}

/// The `<date>` of a snapper `info.xml` (UTC, `YYYY-MM-DD HH:MM:SS`).
fn snapper_date(info: &Path) -> Option<DateTime<Utc>> {
    let xml = std::fs::read_to_string(info).ok()?;
    let (_, rest) = xml.split_once("<date>")?;
    let (d, _) = rest.split_once("</date>")?;
    NaiveDateTime::parse_from_str(d.trim(), "%Y-%m-%d %H:%M:%S")
        .ok()
        .map(|t| t.and_utc())
}

// ---------------------------------------------------------------- S3

/// The key's earlier object versions. `None` when the bucket keeps none
/// (versioning never turned on: its only version is `null`).
async fn s3_versions(st: &AppState, m: &Mount, rel: &str) -> ApiResult<Option<Vec<NativeVersion>>> {
    let op = st.operator(m.connection_id).await?;
    if !op.info().capability().list_with_versions || !op.info().capability().read_with_version {
        return Ok(None);
    }
    let key = vfs::backend_path(m, rel, false);
    let mut l = op.lister_with(&key).versions(true).await?;
    let mut out = Vec::new();
    let mut versioned = false;
    let mut seen = 0;
    while let Some(e) = l.next().await {
        let e = e?;
        // (The listing is by prefix: `a.txt` also finds `a.txt.bak`.)
        if e.path() != key {
            continue;
        }
        seen += 1;
        if seen > MAX_SNAPSHOTS {
            break;
        }
        let md = e.metadata();
        let Some(version) = md.version().filter(|v| !v.is_empty()) else {
            continue;
        };
        if version != "null" {
            versioned = true;
        }
        if md.is_deleted() || md.is_current() == Some(true) || version == "null" {
            continue;
        }
        let taken = vfs::meta_mtime(md);
        out.push(NativeVersion {
            id: format!("s3:{version}"),
            source: Source::S3,
            label: None,
            size: md.content_length() as i64,
            mtime: taken,
            taken,
            etag: md.etag().map(str::to_string),
            at: Place::S3 {
                key: key.clone(),
                version: version.to_string(),
            },
        });
    }
    Ok(versioned.then_some(out))
}

/// The version's whole content, for a restore.
pub async fn read_all(v: &NativeVersion, st: &AppState, m: &Mount) -> ApiResult<ByteStream> {
    v.read(st, m, 0, v.size.max(0) as u64).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn snapper_dates_read_as_utc() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("info.xml");
        std::fs::write(
            &p,
            "<snapshot><num>4</num><date>2026-12-01 08:30:00</date></snapshot>",
        )
        .unwrap();
        assert_eq!(
            snapper_date(&p).unwrap().to_rfc3339(),
            "2026-12-01T08:30:00+00:00"
        );
        std::fs::write(&p, "<snapshot><date>soon</date></snapshot>").unwrap();
        assert!(snapper_date(&p).is_none());
        assert!(snapper_date(&d.path().join("missing.xml")).is_none());
    }

    #[test]
    fn odd_snapshot_names_are_refused() {
        let d = tempfile::tempdir().unwrap();
        let set = Set {
            dir: d.path().to_path_buf(),
            inner: PathBuf::from("a.txt"),
        };
        for name in ["..", ".", "a/b", ""] {
            assert!(snapshot_version(&set, name).is_none(), "{name}");
        }
    }
}
