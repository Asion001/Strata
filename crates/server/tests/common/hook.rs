#![allow(dead_code)]
//! A layer over a connection's backend that runs a hook before its
//! operations: it can fail them, or change things at just that moment.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use futures::future::BoxFuture;
use opendal::raw::*;
use opendal::{
    Buffer, BytesRange, Capability, Error, ErrorKind, Metadata, MetadataBuilder, OperationContext,
    Result,
};
use strata_server::AppState;

/// Runs before each stat, read, write, list and delete of the backend, with the
/// operation's name and path; an error is the operation's.
pub type Hook = Arc<dyn Fn(&'static str, String) -> BoxFuture<'static, Result<()>> + Send + Sync>;

#[derive(Clone)]
pub struct Hooked {
    pub hook: Hook,
    /// List entries without their times, like some backends.
    pub no_times: bool,
}

impl Layer for Hooked {
    fn apply_service(&self, inner: Servicer) -> Servicer {
        Arc::new(HookedService {
            inner,
            layer: self.clone(),
        })
    }
}

impl std::fmt::Debug for Hooked {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Hooked")
    }
}

struct HookedService {
    inner: Servicer,
    layer: Hooked,
}

impl std::fmt::Debug for HookedService {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("HookedService")
    }
}

struct HookedIo<T> {
    inner: T,
    path: String,
    layer: Hooked,
}

impl oio::Read for HookedIo<oio::Reader> {
    async fn open(&self, range: BytesRange) -> Result<(RpRead, Box<dyn oio::ReadStreamDyn>)> {
        (self.layer.hook)("read", self.path.clone()).await?;
        self.inner.open(range).await
    }
    async fn read(&self, range: BytesRange) -> Result<(RpRead, Buffer)> {
        (self.layer.hook)("read", self.path.clone()).await?;
        self.inner.read(range).await
    }
}

impl oio::List for HookedIo<oio::Lister> {
    async fn next(&mut self) -> Result<Option<oio::Entry>> {
        (self.layer.hook)("list", self.path.clone()).await?;
        let e = self.inner.next().await?;
        Ok(e.map(|e| match self.layer.no_times {
            true => {
                let mut bare = MetadataBuilder::dir();
                if e.mode().is_file() {
                    bare.set_file(0);
                }
                oio::Entry::new(e.path(), bare.build())
            }
            false => e,
        }))
    }
}

impl oio::Write for HookedIo<oio::Writer> {
    async fn write(&mut self, bs: Buffer) -> Result<()> {
        (self.layer.hook)("write", self.path.clone()).await?;
        self.inner.write(bs).await
    }
    async fn close(&mut self) -> Result<Metadata> {
        self.inner.close().await
    }
    async fn abort(&mut self) -> Result<()> {
        self.inner.abort().await
    }
}

impl oio::Delete for HookedIo<oio::Deleter> {
    async fn delete(&mut self, path: &str, args: OpDelete) -> Result<()> {
        (self.layer.hook)("delete", path.to_string()).await?;
        self.inner.delete(path, args).await
    }
    async fn close(&mut self) -> Result<()> {
        self.inner.close().await
    }
}

impl Service for HookedService {
    type Reader = oio::Reader;
    type Writer = oio::Writer;
    type Lister = oio::Lister;
    type Deleter = oio::Deleter;
    type Copier = oio::Copier;
    type Composer = oio::Composer;

    fn info(&self) -> ServiceInfo {
        self.inner.info()
    }
    fn capability(&self) -> Capability {
        self.inner.capability()
    }
    async fn create_dir(
        &self,
        ctx: &OperationContext,
        path: &str,
        args: OpCreateDir,
    ) -> Result<RpCreateDir> {
        self.inner.create_dir(ctx, path, args).await
    }
    async fn stat(&self, ctx: &OperationContext, path: &str, args: OpStat) -> Result<RpStat> {
        (self.layer.hook)("stat", path.to_string()).await?;
        self.inner.stat(ctx, path, args).await
    }
    fn read(&self, ctx: &OperationContext, path: &str, args: OpRead) -> Result<oio::Reader> {
        Ok(Box::new(HookedIo {
            inner: self.inner.read(ctx, path, args)?,
            path: path.to_string(),
            layer: self.layer.clone(),
        }))
    }
    fn write(&self, ctx: &OperationContext, path: &str, args: OpWrite) -> Result<oio::Writer> {
        Ok(Box::new(HookedIo {
            inner: self.inner.write(ctx, path, args)?,
            path: path.to_string(),
            layer: self.layer.clone(),
        }))
    }
    fn delete(&self, ctx: &OperationContext) -> Result<oio::Deleter> {
        Ok(Box::new(HookedIo {
            inner: self.inner.delete(ctx)?,
            path: String::new(),
            layer: self.layer.clone(),
        }))
    }
    fn list(&self, ctx: &OperationContext, path: &str, args: OpList) -> Result<oio::Lister> {
        Ok(Box::new(HookedIo {
            inner: self.inner.list(ctx, path, args)?,
            path: path.to_string(),
            layer: self.layer.clone(),
        }))
    }
    fn copy(
        &self,
        ctx: &OperationContext,
        from: &str,
        to: &str,
        args: OpCopy,
    ) -> Result<oio::Copier> {
        self.inner.copy(ctx, from, to, args)
    }
    fn compose(
        &self,
        ctx: &OperationContext,
        path: &str,
        args: OpCompose,
    ) -> Result<oio::Composer> {
        self.inner.compose(ctx, path, args)
    }
    async fn rename(
        &self,
        ctx: &OperationContext,
        from: &str,
        to: &str,
        args: OpRename,
    ) -> Result<RpRename> {
        self.inner.rename(ctx, from, to, args).await
    }
    async fn restore(
        &self,
        ctx: &OperationContext,
        path: &str,
        args: OpRestore,
    ) -> Result<RpRestore> {
        self.inner.restore(ctx, path, args).await
    }
    async fn presign(
        &self,
        ctx: &OperationContext,
        path: &str,
        args: OpPresign,
    ) -> Result<RpPresign> {
        self.inner.presign(ctx, path, args).await
    }
}

/// Put `layer` over the connection's operator (until it is built again).
pub async fn hook(st: &AppState, connection: i64, layer: Hooked) {
    st.operator(connection).await.unwrap();
    let mut e = st.ops.get_mut(&connection).unwrap();
    e.0 = e.0.clone().layer(layer);
}

/// At the `n`th `what` (from 1) of `path`, do `act`; other operations pass.
pub fn at(
    what: &'static str,
    path: &str,
    n: usize,
    act: impl Fn() -> Result<()> + Send + Sync + 'static,
) -> Hooked {
    let (path, seen) = (path.to_string(), AtomicUsize::new(0));
    let hook: Hook = Arc::new(move |w, p| {
        let hit = w == what && p == path && seen.fetch_add(1, Ordering::SeqCst) + 1 == n;
        let r = if hit { act() } else { Ok(()) };
        Box::pin(async move { r })
    });
    Hooked {
        hook,
        no_times: false,
    }
}

pub fn broken() -> Result<()> {
    Err(Error::new(ErrorKind::Unexpected, "the disk is on fire"))
}

/// Each `what` on a path that `when` picks fails.
pub fn failing(what: &'static str, when: impl Fn(&str) -> bool + Send + Sync + 'static) -> Hooked {
    let hook: Hook = Arc::new(move |w, p| {
        let r = if w == what && when(&p) {
            broken()
        } else {
            Ok(())
        };
        Box::pin(async move { r })
    });
    Hooked {
        hook,
        no_times: false,
    }
}
