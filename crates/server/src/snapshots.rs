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
    /// `snap:<set>:<snapshot name>` (`set` names the snapshot folder: a
    /// hash of its path) or `s3:<version id>`.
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
    /// The copy in a snapshot, as checked when listed: it must still be that
    /// same file (device and inode) when opened.
    File {
        path: PathBuf,
        dev: u64,
        ino: u64,
    },
    S3 {
        key: String,
        version: String,
    },
}

/// At most this many snapshots (the newest) are looked at per snapshot
/// folder, of at most `MAX_ENTRIES` entries in it; at most this many
/// versions listed, newest first.
const MAX_SNAPSHOTS: usize = 200;
const MAX_ENTRIES: usize = 20_000;
const MAX_VERSIONS: usize = 500;
/// At most this many object versions of a key are looked at.
const MAX_OBJECT_VERSIONS: usize = 2000;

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
            Place::File { path, dev, ino } => {
                read_file(path, (*dev, *ino), self.size, start, end).await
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

/// Bytes `start..end` of the snapshot copy at `path`, if it is still the
/// file (`id`: device and inode) that was checked, at `size`.
async fn read_file(
    path: &Path,
    id: (u64, u64),
    size: i64,
    start: u64,
    end: u64,
) -> ApiResult<ByteStream> {
    let mut f = tokio::fs::File::open(path)
        .await
        .map_err(crate::error::read_error)?;
    // Not something put at its path since (a link out, say).
    let md = f.metadata().await.map_err(crate::error::read_error)?;
    if (md.dev(), md.ino()) != id || md.len() as i64 != size {
        return Err(changed());
    }
    f.seek(io::SeekFrom::Start(start))
        .await
        .map_err(crate::error::read_error)?;
    let want = end.saturating_sub(start);
    let s = tokio_util::io::ReaderStream::new(f.take(want));
    Ok(Box::pin(exactly(s, want)))
}

fn changed() -> ApiError {
    ApiError::Conflict("this version changed on the storage; reload the list".into())
}

/// `s`, which must give exactly `want` bytes: fewer ends it with an error
/// (the copy shrank while being read), so a restore never writes a cut one.
fn exactly(
    s: impl futures::Stream<Item = io::Result<bytes::Bytes>> + Send + 'static,
    want: u64,
) -> impl futures::Stream<Item = io::Result<bytes::Bytes>> + Send + 'static {
    futures::stream::unfold(
        (Box::pin(s), 0u64, false),
        move |(mut s, got, done)| async move {
            if done {
                return None;
            }
            match s.next().await {
                Some(Ok(b)) => {
                    let got = got + b.len() as u64;
                    Some((Ok(b), (s, got, false)))
                }
                Some(Err(e)) => Some((Err(e), (s, got, true))),
                None if got < want => Some((
                    Err(io::Error::new(
                        io::ErrorKind::UnexpectedEof,
                        "the version changed while being read",
                    )),
                    (s, got, true),
                )),
                None => None,
            }
        },
    )
}

/// The earlier versions the storage keeps of the file at `rel` (a raw
/// mount), newest first, without those that look like the current file or
/// a newer version (same size and date, or the same S3 ETag), and who
/// keeps them. `None`: this storage keeps none.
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
            let (file, scope) = (local_file(st, m, rel).await?, local_file(st, m, "").await?);
            let all = tokio::task::spawn_blocking(move || local_versions(&file, &scope))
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
    // (S3 lists a key's versions newest first already, which dates of
    // whole seconds can't always tell.)
    if source != Source::S3 {
        all.sort_by(|a, b| b.taken.cmp(&a.taken).then_with(|| b.id.cmp(&a.id)));
    }
    let mut seen = std::collections::HashSet::new();
    seen.insert((current.size, current.mtime.timestamp()));
    let mut tags = std::collections::HashSet::new();
    tags.extend(current.etag.as_deref().map(bare_etag));
    let kept = all
        .into_iter()
        .filter(|v| match (v.source, v.etag.as_deref()) {
            (Source::S3, Some(t)) => tags.insert(bare_etag(t)),
            (Source::S3, None) => true,
            _ => seen.insert((v.size, v.mtime.timestamp())),
        })
        .take(MAX_VERSIONS)
        .collect();
    Ok(Some((source, kept)))
}

fn bare_etag(t: &str) -> String {
    t.trim_start_matches("W/").trim_matches('"').to_string()
}

/// One version, by its id, looked up directly (not by listing them all,
/// which a ranged read would do again for every range). 404 if the storage
/// doesn't keep it.
pub async fn find(st: &AppState, m: &Mount, rel: &str, id: &str) -> ApiResult<NativeVersion> {
    if m.is_hashed() {
        return Err(ApiError::NotFound);
    }
    match (m.connection_kind.as_str(), id.split_once(':')) {
        ("local", Some(("snap", rest))) => {
            let Some((key, name)) = rest.split_once(':') else {
                return Err(ApiError::NotFound);
            };
            let (key, name) = (key.to_string(), name.to_string());
            let (file, scope) = (local_file(st, m, rel).await?, local_file(st, m, "").await?);
            tokio::task::spawn_blocking(move || {
                let set = sets(&file, &scope).into_iter().find(|s| s.key == key)?;
                snapshot_version(&set, &name)
            })
            .await
            .map_err(|e| ApiError::Internal(e.into()))?
            .ok_or(ApiError::NotFound)
        }
        ("s3", Some(("s3", version))) => s3_version(st, m, rel, version).await,
        _ => Err(ApiError::NotFound),
    }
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
    /// Names it in ids (`set_key`): the same folder keeps it, whichever
    /// others come and go.
    key: String,
    /// A `.snapshots` folder, which may hold snapper's layout (`.zfs`
    /// doesn't).
    snapper: bool,
    dir: PathBuf,
    inner: PathBuf,
    /// The mount's own folder inside each snapshot: a copy must be in it.
    within: PathBuf,
}

/// A short, stable name for a snapshot folder (its path isn't shown).
fn set_key(dir: &Path) -> String {
    blake3::hash(dir.as_os_str().as_encoded_bytes()).to_hex()[..12].to_string()
}

/// When a snapshot was taken, at the earliest: the later of its folder's
/// creation time and its date. (A snapshot's root can carry the times of
/// the folder it copies; neither is ever after the snapshot was taken.)
fn made_at(md: &std::fs::Metadata) -> Option<std::time::SystemTime> {
    match (md.created().ok(), md.modified().ok()) {
        (Some(a), Some(b)) => Some(a.max(b)),
        (a, b) => a.or(b),
    }
}

/// A folder itself, not a link to one.
fn real_dir(p: &Path) -> bool {
    p.symlink_metadata().is_ok_and(|m| m.is_dir())
}

/// Snapshot folders that cover `file`: `.zfs/snapshot` or `.snapshots` in
/// the file's folder or one above it, on the same filesystem (a btrfs
/// subvolume or ZFS dataset ends where the device changes). `scope` is the
/// mount's folder: a snapshot taken above it holds other folders too, and
/// only its copy of `scope` counts.
fn sets(file: &Path, scope: &Path) -> Vec<Set> {
    let (Ok(file), Ok(scope)) = (file.canonicalize(), scope.canonicalize()) else {
        return Vec::new();
    };
    if !file.starts_with(&scope) {
        return Vec::new();
    }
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
        let within = scope.strip_prefix(d).unwrap_or(Path::new("")).to_path_buf();
        for (s, snapper) in [
            (d.join(".zfs/snapshot"), false),
            (d.join(".snapshots"), true),
        ] {
            if s.parent().is_some_and(real_dir) && real_dir(&s) {
                found.push(Set {
                    key: set_key(&s),
                    snapper,
                    dir: s,
                    inner: inner.to_path_buf(),
                    within: within.clone(),
                });
            }
        }
        dir = d.parent();
    }
    found
}

fn local_versions(file: &Path, scope: &Path) -> Option<Vec<NativeVersion>> {
    let sets = sets(file, scope);
    if sets.is_empty() {
        return None;
    }
    let mut out = Vec::new();
    for set in sets {
        let Ok(rd) = std::fs::read_dir(&set.dir) else {
            continue;
        };
        // The newest snapshots first (by their folder's date), so a long
        // history keeps its recent end.
        let mut names: Vec<(std::time::SystemTime, String)> = rd
            .flatten()
            .take(MAX_ENTRIES)
            .filter_map(|e| {
                let at = made_at(&e.metadata().ok()?)?;
                Some((at, e.file_name().to_str()?.to_string()))
            })
            .collect();
        names.sort_by(|a, b| b.cmp(a));
        for (_, name) in names.into_iter().take(MAX_SNAPSHOTS) {
            if let Some(v) = snapshot_version(&set, &name) {
                out.push(v);
            }
        }
    }
    Some(out)
}

/// The file in snapshot `name` of `set`, if it is there as a regular file
/// inside that snapshot's copy of the mount's folder (a link that leads out
/// of it counts as none, as does a snapshot that is itself a link).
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
    if !real_dir(&entry) {
        return None;
    }
    // snapper keeps the tree in `<n>/snapshot`, next to `<n>/info.xml`
    // (only in `.snapshots`, and only with both: a snapshot of a folder
    // that has a `snapshot` folder of its own is read as it is).
    let snapper = entry.join("snapshot");
    let info = entry.join("info.xml");
    let is_snapper =
        set.snapper && real_dir(&snapper) && info.symlink_metadata().is_ok_and(|m| m.is_file());
    let (root, taken) = if is_snapper {
        let taken = snapper_date(&info);
        (snapper, taken)
    } else {
        (entry, None)
    };
    let root = root.canonicalize().ok()?;
    // The snapshot's copy of the mount's folder, reached without links
    // (one there could lead to another folder of the snapshot).
    let limit = root.join(&set.within);
    let file = root.join(&set.inner).canonicalize().ok()?;
    if limit.canonicalize().ok()? != limit || !file.starts_with(&limit) {
        return None;
    }
    let md = std::fs::metadata(&file).ok()?;
    if !md.is_file() {
        return None;
    }
    let mtime = DateTime::from_timestamp(md.mtime(), md.mtime_nsec() as u32)?;
    let taken = taken.or_else(|| {
        let t = made_at(&std::fs::metadata(&root).ok()?)?;
        Some(DateTime::<Utc>::from(t))
    })?;
    Some(NativeVersion {
        id: format!("snap:{}:{name}", set.key),
        source: Source::Snapshot,
        label: Some(name.to_string()),
        size: md.len() as i64,
        mtime,
        taken,
        etag: None,
        at: Place::File {
            path: file,
            dev: md.dev(),
            ino: md.ino(),
        },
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
    let (mut seen, mut others) = (0, 0);
    // When the next newer version of the key was written: the listing
    // gives a key's versions newest first. (Delete markers aren't listed,
    // so a version deleted and written again dates from the new one.)
    let mut newer: Option<DateTime<Utc>> = None;
    while let Some(e) = l.next().await {
        let e = e?;
        // The listing is by prefix (`a.txt` also finds `a.txt.bak`), in key
        // order: the key's own versions come first, then longer keys.
        if e.path() != key {
            others += 1;
            if seen > 0 || others > MAX_OBJECT_VERSIONS {
                break;
            }
            continue;
        }
        seen += 1;
        if seen > MAX_OBJECT_VERSIONS {
            break;
        }
        let md = e.metadata();
        let Some(version) = md.version().filter(|v| !v.is_empty()) else {
            continue;
        };
        if version != "null" {
            versioned = true;
        }
        let replaced = newer;
        newer = Some(vfs::meta_mtime(md));
        // (`null` is what the key held before versioning was turned on.)
        if md.is_deleted() || md.is_current() == Some(true) {
            continue;
        }
        let mut v = object_version(&key, version, md);
        v.taken = replaced.unwrap_or(v.mtime);
        out.push(v);
    }
    Ok(versioned.then_some(out))
}

fn object_version(key: &str, version: &str, md: &opendal::Metadata) -> NativeVersion {
    let at = vfs::meta_mtime(md);
    NativeVersion {
        id: format!("s3:{version}"),
        source: Source::S3,
        label: None,
        size: md.content_length() as i64,
        mtime: at,
        taken: at,
        etag: md.etag().map(str::to_string),
        at: Place::S3 {
            key: key.to_string(),
            version: version.to_string(),
        },
    }
}

/// One object version of the key, by its id.
async fn s3_version(
    st: &AppState,
    m: &Mount,
    rel: &str,
    version: &str,
) -> ApiResult<NativeVersion> {
    // (Version ids are short and URL-safe; anything else isn't one.)
    let plausible = !version.is_empty()
        && version.len() <= 1024
        && version
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-+=/".contains(&b));
    let op = st.operator(m.connection_id).await?;
    let cap = op.info().capability();
    if !plausible || !cap.stat_with_version || !cap.read_with_version {
        return Err(ApiError::NotFound);
    }
    let key = vfs::backend_path(m, rel, false);
    let md = match op.stat_with(&key).version(version).await {
        Ok(md) => md,
        // (A storage that can't answer now says so; one that refuses the
        // id, such as `null` where versioning was never on, doesn't keep it.)
        Err(e) if e.is_temporary() => return Err(e.into()),
        Err(_) => return Err(ApiError::NotFound),
    };
    if md.is_deleted() || md.is_dir() {
        return Err(ApiError::NotFound);
    }
    // Not the object now (a stat by version doesn't say whether it is; on a
    // bucket without versioning, `null` is it).
    let now = match op.stat(&key).await {
        Ok(now) => now.version().unwrap_or("null").to_string(),
        Err(e) if e.kind() == opendal::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(e.into()),
    };
    if now == version {
        return Err(ApiError::NotFound);
    }
    Ok(object_version(&key, version, &md))
}

/// The version's whole content, for a restore.
pub async fn read_all(v: &NativeVersion, st: &AppState, m: &Mount) -> ApiResult<ByteStream> {
    v.read(st, m, 0, v.size.max(0) as u64).await
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn drain(mut s: ByteStream) -> io::Result<Vec<u8>> {
        let mut out = Vec::new();
        while let Some(b) = s.next().await {
            out.extend_from_slice(&b?);
        }
        Ok(out)
    }

    #[tokio::test]
    async fn a_copy_swapped_or_shrunk_after_the_check_is_refused() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("a.txt");
        std::fs::write(&p, b"0123456789").unwrap();
        let md = std::fs::metadata(&p).unwrap();
        let id = (md.dev(), md.ino());
        let s = read_file(&p, id, 10, 2, 6).await.unwrap();
        assert_eq!(drain(s).await.unwrap(), b"2345");
        // Another size than listed, or another file at the path.
        assert!(matches!(
            read_file(&p, id, 11, 0, 11).await,
            Err(ApiError::Conflict(_))
        ));
        let other = d.path().join("b.txt");
        std::fs::write(&other, b"secret!!!!").unwrap();
        std::fs::remove_file(&p).unwrap();
        std::os::unix::fs::symlink(&other, &p).unwrap();
        assert!(matches!(
            read_file(&p, id, 10, 0, 10).await,
            Err(ApiError::Conflict(_))
        ));
        // Shrunk while being read: an error, never a short copy.
        std::fs::remove_file(&p).unwrap();
        std::fs::write(&p, b"0123456789").unwrap();
        let md = std::fs::metadata(&p).unwrap();
        let s = read_file(&p, (md.dev(), md.ino()), 10, 0, 10)
            .await
            .unwrap();
        std::fs::OpenOptions::new()
            .write(true)
            .open(&p)
            .unwrap()
            .set_len(3)
            .unwrap();
        let e = drain(s).await.unwrap_err();
        assert_eq!(e.kind(), io::ErrorKind::UnexpectedEof);
    }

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
            key: String::new(),
            snapper: true,
            dir: d.path().to_path_buf(),
            inner: PathBuf::from("a.txt"),
            within: PathBuf::new(),
        };
        for name in ["..", ".", "a/b", ""] {
            assert!(snapshot_version(&set, name).is_none(), "{name}");
        }
    }
}
