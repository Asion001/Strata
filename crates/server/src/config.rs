use std::path::PathBuf;

use anyhow::{Context, Result};

#[derive(Clone, Debug)]
pub struct Config {
    pub database_url: String,
    pub bind: String,
    /// Server state: upload staging and thumbnail cache. Never inside
    /// `local_base`, so no connection can reach it.
    pub data_dir: PathBuf,
    /// Local connections live below this folder.
    pub local_base: PathBuf,
    /// Folder (below `local_base`) of the default connection that holds every
    /// user's private hashed root (`<store>/users/<id>`).
    pub default_store: String,
    /// Folder (below `local_base`) offered as a plain-files connection.
    pub files_dir: String,
    /// Built SvelteKit app (adapter-static output).
    pub web_dir: PathBuf,
    /// Key material for credential encryption and share-link keys.
    pub secret_key: String,
    pub admin_user: Option<String>,
    pub admin_password: Option<String>,
    pub cookie_secure: bool,
    pub session_days: i64,
    pub gc_grace_hours: i64,
    /// How long a raw folder listing is trusted before rescanning the backend.
    pub raw_ttl_secs: i64,
    /// Answer a stale raw listing from the cache and rescan in the background
    /// (changes reach clients through the journal), instead of making the
    /// request wait for the rescan. A never-scanned folder always waits.
    pub raw_background_rescan: bool,
    /// Seconds between health probes of each connection (jittered).
    pub probe_secs: u64,
    /// Days deleted items stay in the trash; 0 turns the trash off (deletes
    /// are permanent).
    pub trash_days: i64,
    /// How long an operation waits for another one writing the same name
    /// (or committing the same upload) before giving up.
    pub busy_wait_ms: u64,
    /// Previews made at once (STRATA_PREVIEW_WORKERS; default: CPU cores).
    pub preview_workers: usize,
    /// Preview cache size cap in MB (STRATA_PREVIEW_CACHE_MB, default 10240).
    pub preview_cache_mb: u64,
}

impl Config {
    pub fn from_env() -> Result<Self> {
        Self::read(|name| std::env::var(name).ok())
    }

    /// The configuration from the variables `var` looks up (empty ones
    /// count as not set).
    pub fn read(var: impl Fn(&str) -> Option<String>) -> Result<Self> {
        let env = |name: &str| var(name).filter(|v| !v.is_empty());
        let data_dir = PathBuf::from(env("STRATA_DATA_DIR").unwrap_or_else(|| "./data".into()));
        Self {
            database_url: env("DATABASE_URL").context("DATABASE_URL is required")?,
            bind: env("STRATA_BIND").unwrap_or_else(|| "0.0.0.0:8080".into()),
            local_base: env("STRATA_LOCAL_BASE")
                .map(PathBuf::from)
                .unwrap_or_else(|| data_dir.join("local")),
            default_store: env("STRATA_DEFAULT_STORE").unwrap_or_else(|| "blobs".into()),
            files_dir: env("STRATA_FILES_DIR").unwrap_or_else(|| "files".into()),
            web_dir: PathBuf::from(env("STRATA_WEB_DIR").unwrap_or_else(|| "./web/build".into())),
            secret_key: env("STRATA_SECRET_KEY")
                .context("STRATA_SECRET_KEY is required (long random string)")?,
            admin_user: env("STRATA_ADMIN_USER"),
            admin_password: env("STRATA_ADMIN_PASSWORD"),
            cookie_secure: env("STRATA_COOKIE_SECURE")
                .map(|v| v != "false" && v != "0")
                .unwrap_or(true),
            session_days: env("STRATA_SESSION_DAYS")
                .and_then(|v| v.parse().ok())
                .unwrap_or(30),
            gc_grace_hours: env("STRATA_GC_GRACE_HOURS")
                .and_then(|v| v.parse().ok())
                .unwrap_or(24),
            raw_ttl_secs: env("STRATA_RAW_TTL_SECS")
                .and_then(|v| v.parse().ok())
                .unwrap_or(30),
            raw_background_rescan: env("STRATA_RAW_BACKGROUND_RESCAN")
                .map(|v| v != "false" && v != "0")
                .unwrap_or(true),
            probe_secs: env("STRATA_PROBE_SECS")
                .and_then(|v| v.parse().ok())
                .map(|s: u64| s.max(5))
                .unwrap_or(60),
            trash_days: env("STRATA_TRASH_DAYS")
                .and_then(|v| v.parse().ok())
                .map(|d: i64| d.clamp(0, 3650))
                .unwrap_or(30),
            busy_wait_ms: env("STRATA_BUSY_WAIT_MS")
                .and_then(|v| v.parse().ok())
                .map(|ms: u64| ms.min(3_600_000))
                .unwrap_or(60_000),
            preview_workers: env("STRATA_PREVIEW_WORKERS")
                .and_then(|v| v.parse().ok())
                .map(|n: usize| n.clamp(1, 256))
                .unwrap_or_else(|| std::thread::available_parallelism().map_or(2, |n| n.get())),
            preview_cache_mb: env("STRATA_PREVIEW_CACHE_MB")
                .and_then(|v| v.parse().ok())
                .unwrap_or(10_240),
            data_dir,
        }
        .checked()
    }

    /// Refuse a state dir inside the storage base: users could reach it
    /// through a local connection.
    pub fn checked(self) -> Result<Self> {
        let abs = |p: &std::path::Path| std::path::absolute(p).unwrap_or_else(|_| p.to_path_buf());
        let (d, l) = (abs(&self.data_dir), abs(&self.local_base));
        let store = strata_storage::paths::normalize(&self.default_store)
            .map_err(|e| anyhow::anyhow!("STRATA_DEFAULT_STORE: {e}"))?;
        let files = strata_storage::paths::normalize(&self.files_dir)
            .map_err(|e| anyhow::anyhow!("STRATA_FILES_DIR: {e}"))?;
        let overlap = |a: &str, b: &str| strata_storage::paths::strip_prefix(a, b).is_some();
        if store.is_empty()
            || files.is_empty()
            || overlap(&store, &files)
            || overlap(&files, &store)
        {
            anyhow::bail!(
                "STRATA_DEFAULT_STORE and STRATA_FILES_DIR must be separate, non-empty folders"
            );
        }
        if d.starts_with(&l) {
            anyhow::bail!(
                "STRATA_DATA_DIR ({}) must not be inside STRATA_LOCAL_BASE ({})",
                d.display(),
                l.display()
            );
        }
        Ok(self)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(vars: &[(&str, &str)]) -> Result<Config> {
        let needed = [
            ("DATABASE_URL", "postgres://db"),
            ("STRATA_SECRET_KEY", "s"),
        ];
        Config::read(|name| {
            let all = vars.iter().chain(&needed);
            all.into_iter()
                .find(|(n, _)| *n == name)
                .map(|(_, v)| v.to_string())
        })
    }

    #[test]
    fn defaults() {
        let c = read(&[("STRATA_BIND", ""), ("STRATA_TRASH_DAYS", "many")]).unwrap();
        assert_eq!(c.bind, "0.0.0.0:8080");
        assert_eq!(c.data_dir, PathBuf::from("./data"));
        assert_eq!(c.local_base, PathBuf::from("./data/local"));
        assert_eq!(
            (c.default_store.as_str(), c.files_dir.as_str()),
            ("blobs", "files")
        );
        assert!(c.cookie_secure && c.raw_background_rescan);
        assert_eq!(
            (c.session_days, c.gc_grace_hours, c.trash_days),
            (30, 24, 30)
        );
        assert_eq!(
            (c.raw_ttl_secs, c.probe_secs, c.busy_wait_ms),
            (30, 60, 60_000)
        );
        assert_eq!((c.admin_user, c.admin_password), (None, None));
    }

    #[test]
    fn values_are_read_and_kept_in_range() {
        let c = read(&[
            ("STRATA_DATA_DIR", "/state"),
            ("STRATA_LOCAL_BASE", "/storage"),
            ("STRATA_COOKIE_SECURE", "false"),
            ("STRATA_RAW_BACKGROUND_RESCAN", "0"),
            ("STRATA_PROBE_SECS", "1"),
            ("STRATA_TRASH_DAYS", "-5"),
            ("STRATA_BUSY_WAIT_MS", "99999999"),
            ("STRATA_ADMIN_USER", "admin"),
        ])
        .unwrap();
        assert_eq!(c.local_base, PathBuf::from("/storage"));
        assert!(!c.cookie_secure && !c.raw_background_rescan);
        assert_eq!(
            (c.probe_secs, c.trash_days, c.busy_wait_ms),
            (5, 0, 3_600_000)
        );
        assert_eq!(c.admin_user.as_deref(), Some("admin"));
    }

    #[test]
    fn what_is_missing_or_overlaps_is_refused() {
        for (var, says) in [
            (("DATABASE_URL", ""), "DATABASE_URL"),
            (("STRATA_SECRET_KEY", ""), "STRATA_SECRET_KEY"),
            (("STRATA_DEFAULT_STORE", "a/../b"), "STRATA_DEFAULT_STORE"),
            (("STRATA_FILES_DIR", "blobs/in"), "separate"),
            (("STRATA_DATA_DIR", "/s/data"), "inside STRATA_LOCAL_BASE"),
        ] {
            let e = read(&[var, ("STRATA_LOCAL_BASE", "/s")]).unwrap_err();
            assert!(e.to_string().contains(says), "{var:?}: {e}");
        }
    }
}
