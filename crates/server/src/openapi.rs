//! The HTTP API as an OpenAPI 3.1 document, generated from the code
//! (utoipa) and served at `/api/v1/openapi.json`. A snapshot is committed at
//! `api/openapi.json`; a test fails when the two differ (run it with
//! `UPDATE_OPENAPI=1` to rewrite the snapshot), and the web client's types
//! are generated from that snapshot.
//!
//! Request bodies use the handlers' own types. Responses that handlers build
//! with `json!` are described by the `*Body` types here; Schemathesis checks
//! every operation's responses against them in CI.

#![allow(dead_code)] // (the stubs below only carry the documentation)

use chrono::{DateTime, Utc};
use serde::Serialize;
use utoipa::openapi::link::LinkBuilder;
use utoipa::openapi::path::Operation;
use utoipa::openapi::security::{
    ApiKey, ApiKeyValue, HttpAuthScheme, HttpBuilder, SecurityRequirement, SecurityScheme,
};
use utoipa::openapi::{ContentBuilder, OpenApi as Doc, RefOr, ResponseBuilder};
use utoipa::{Modify, OpenApi, ToSchema};

use crate::app_passwords::{AllowReq, AppCode, AppPassword};
use crate::auth::{ChangePasswordReq, CreateUserReq, LoginReq, SetPasswordReq, User};
use crate::connections::{ConnectionView, TestReq, UpsertReq};
use crate::error::Existing;
use crate::files::{DeleteBody, DeleteResult, FromTo, PathBody};
use crate::journal::FeedEntry;
use crate::mounts::{CreateReq as MountInput, Mount};
use crate::shares::{CreateReq as ShareInput, Share, UnlockReq};
use crate::trash::Item as TrashItem;
use crate::uploads::{ChunkSpec, CommitReq, CreateReq as UploadInput};
use crate::versions::Version;
use crate::vfs::{Entry, SearchHit};

// ---------------------------------------------------------------- schemas

/// Every error: a message for people (never internal details).
#[derive(Serialize, ToSchema)]
pub struct ErrorBody {
    pub error: String,
    /// On 412: the file's current version, if it exists.
    #[schema(nullable)]
    pub etag: Option<String>,
    /// "exists" on a 409 when the destination name is taken.
    #[schema(nullable)]
    pub code: Option<String>,
    /// With `code: "exists"`: what is there.
    #[schema(nullable)]
    pub details: Option<Existing>,
    /// A delete (without `keep_going`) that failed part-way: the trash ids
    /// of the items it had already moved to the trash, for an undo.
    #[schema(nullable)]
    pub trash_ids: Option<Vec<i64>>,
}

/// An answer with nothing to say.
#[derive(Serialize, ToSchema)]
pub struct EmptyBody {}

/// Bytes of a file, as stored.
#[derive(ToSchema)]
#[schema(value_type = String, format = Binary)]
pub struct Binary(Vec<u8>);

#[derive(Serialize, ToSchema)]
pub struct HealthBody {
    pub ok: bool,
    pub version: Option<String>,
}

#[derive(Serialize, ToSchema)]
pub struct LoginBody {
    pub user: User,
    /// A session token for `Authorization: Bearer` (the response also sets
    /// the session cookie).
    pub token: String,
}

/// An app asking to be connected.
#[derive(Serialize, ToSchema)]
pub struct ConnectBody {
    /// The app, as it named itself.
    pub client: String,
}

#[derive(Serialize, ToSchema)]
pub struct ConnectionTestBody {
    pub ok: bool,
    /// The backend's message: admins only.
    #[schema(nullable)]
    pub error: Option<String>,
    /// Why it failed, in plain words.
    #[schema(nullable)]
    pub reason: Option<String>,
    pub note: Option<String>,
}

/// A new mount, and other mounts showing an overlapping folder.
#[derive(Serialize, ToSchema)]
pub struct MountCreatedBody {
    #[serde(flatten)]
    pub mount: Mount,
    pub overlaps: Vec<String>,
}

#[derive(Serialize, ToSchema)]
pub struct ScanBody {
    pub started: bool,
    pub reason: Option<String>,
}

#[derive(Serialize, ToSchema)]
pub struct ListingMount {
    pub id: i64,
    pub path: String,
    pub mode: String,
    pub connection_name: String,
    pub connection_kind: String,
    pub offline: bool,
    /// Deletes here go to the trash (else they are permanent).
    pub trash: bool,
}

#[derive(Serialize, ToSchema)]
pub struct ListingBody {
    pub path: String,
    /// Whose listing this is.
    pub user: i64,
    pub mount: ListingMount,
    pub entries: Vec<Entry>,
}

#[derive(Serialize, ToSchema)]
pub struct StatBody {
    pub path: String,
    pub name: String,
    pub is_dir: bool,
    pub size: i64,
    pub mtime: DateTime<Utc>,
    #[schema(nullable)]
    pub etag: Option<String>,
    pub mode: String,
}

#[derive(Serialize, ToSchema)]
pub struct PathResultBody {
    pub path: String,
}

/// A deleted connection.
#[derive(Serialize, ToSchema)]
pub struct ConnectionDeletedBody {
    /// Trashed items from its local folder that couldn't be removed (the
    /// folder couldn't be reached, or removing failed); they stay in its
    /// `.strata-trash` folder.
    pub left_on_storage: usize,
}

#[derive(Serialize, ToSchema)]
pub struct PlaceholdersBody {
    /// ThumbHash (base64) by file name, for the folder's images that have one
    /// (made with their small preview).
    pub hashes: std::collections::BTreeMap<String, String>,
}

#[derive(Serialize, ToSchema)]
pub struct DeletedBody {
    pub deleted: i64,
    /// How many of them went to the trash.
    pub trashed: i64,
    /// The trash ids of the items that went to the trash (for an undo), in
    /// request order. Items deleted for good have none (nor, rarely, one
    /// whose move is still being completed), so this can be shorter than
    /// `paths`.
    pub trash_ids: Vec<i64>,
    /// One entry per path, in request order.
    pub results: Vec<DeleteResult>,
}

#[derive(Serialize, ToSchema)]
pub struct TrashListBody {
    /// Days an item stays before it is purged (0: the trash is off).
    pub retention_days: i64,
    /// Newest first.
    pub items: Vec<TrashItem>,
    /// More items are older than the last one (ask with `before`).
    pub more: bool,
}

#[derive(Serialize, ToSchema)]
pub struct PurgedBody {
    pub purged: i64,
    /// Items that could not be removed now (their storage is offline);
    /// they stay in the trash.
    pub failed: i64,
}

#[derive(Serialize, ToSchema)]
pub struct SearchBody {
    pub hits: Vec<SearchHit>,
}

#[derive(Serialize, ToSchema)]
pub struct SavedBody {
    pub path: String,
    pub size: i64,
    pub mtime: DateTime<Utc>,
    pub etag: String,
}

/// A file's earlier versions.
#[derive(Serialize, ToSchema)]
pub struct VersionsBody {
    /// Newest first.
    pub versions: Vec<Version>,
    /// False where neither Strata nor the storage keeps versions (a raw
    /// folder without snapshots, a bucket without versioning).
    pub supported: bool,
    /// Who keeps this file's versions (none where `supported` is false).
    pub keeper: Option<crate::snapshots::Source>,
    /// The file's version now (as its content's ETag): a restore's If-Match.
    pub etag: String,
}

#[derive(Serialize, ToSchema)]
pub struct UploadCreatedBody {
    pub id: String,
    /// Indexes of the chunks the server still needs.
    pub missing: Vec<i64>,
}

#[derive(Serialize, ToSchema)]
pub struct UploadStatusBody {
    pub id: String,
    pub path: String,
    pub size: i64,
    pub missing: Vec<i64>,
}

#[derive(Serialize, ToSchema)]
pub struct CommittedBody {
    pub path: String,
    pub name: String,
    pub size: i64,
    pub mtime: DateTime<Utc>,
    #[schema(nullable)]
    pub etag: Option<String>,
}

#[derive(Serialize, ToSchema)]
pub struct ChangesBody {
    /// Pass back as `cursor` to get what changed since.
    pub cursor: String,
    pub more: bool,
    pub changes: Vec<FeedEntry>,
}

#[derive(Serialize, ToSchema)]
pub struct ResyncBody {
    pub error: String,
    /// The cursor is too old: list again from scratch.
    pub resync: bool,
}

/// A public share: locked (`needs_password`), a folder (with `entries`) or
/// a file (with `size` and `mtime`).
#[derive(Serialize, ToSchema)]
pub struct ShareInfoBody {
    pub name: String,
    pub is_dir: bool,
    pub needs_password: bool,
    pub path: Option<String>,
    pub entries: Option<Vec<Entry>>,
    pub size: Option<i64>,
    pub mtime: Option<DateTime<Utc>>,
}

#[derive(Serialize, ToSchema)]
pub struct UnlockBody {
    /// Pass as `k` to the other public routes (null: no password needed).
    #[schema(nullable)]
    pub key: Option<String>,
}

// ---------------------------------------------------------------- operations
// Stubs carrying each route's documentation; the handlers are in their
// modules. Shared error answers (400, 401, 403, 404, 415, 422, 500) are
// added to every operation by `Defaults` below.

macro_rules! stub {
    ($($name:ident),* $(,)?) => { $( fn $name() {} )* };
}

#[utoipa::path(get, path = "/healthz", tag = "health", responses(
    (status = 200, body = HealthBody), (status = 503, description = "The database doesn't answer", body = HealthBody)))]
fn healthz() {}
#[utoipa::path(get, path = "/api/health", tag = "health", responses(
    (status = 200, body = HealthBody), (status = 503, description = "The database doesn't answer", body = HealthBody)))]
fn health() {}
#[utoipa::path(get, path = "/api/v1/openapi.json", tag = "health", responses(
    (status = 200, description = "This document", content_type = "application/json", body = Object)))]
fn openapi_json() {}

#[utoipa::path(post, path = "/api/auth/login", tag = "auth", request_body = LoginReq, responses(
    (status = 200, description = "Signed in; sets the session cookie", body = LoginBody)))]
fn login() {}
#[utoipa::path(post, path = "/api/auth/logout", tag = "auth", responses(
    (status = 200, description = "Signed out (the session ends, the cookie is cleared)", body = EmptyBody)))]
fn logout() {}
#[utoipa::path(get, path = "/api/auth/me", tag = "auth", responses((status = 200, body = User)))]
fn me() {}
#[utoipa::path(post, path = "/api/auth/password", tag = "auth", request_body = ChangePasswordReq,
    responses((status = 200, body = EmptyBody)))]
fn change_password() {}

#[utoipa::path(get, path = "/api/app-passwords", tag = "auth", responses((status = 200, body = Vec<AppPassword>)))]
fn list_app_passwords() {}
#[utoipa::path(post, path = "/api/app-passwords", tag = "auth", responses(
    (status = 200, description = "A password for a phone app, to show as a QR code", body = AppCode)))]
fn create_app_password() {}
#[utoipa::path(delete, path = "/api/app-passwords/{id}", tag = "auth", params(("id" = i64, Path),
    ("unused" = Option<bool>, Query, description = "Only if it is a QR code no app has used")), responses(
    (status = 200, description = "That app is signed out", body = EmptyBody)))]
fn delete_app_password() {}
#[utoipa::path(get, path = "/api/connect/{flow}", tag = "auth", params(("flow" = String, Path)), responses(
    (status = 200, description = "The app waiting to be allowed", body = ConnectBody)))]
fn connect_info() {}
#[utoipa::path(post, path = "/api/connect/{flow}", tag = "auth", params(("flow" = String, Path)), request_body = AllowReq, responses(
    (status = 200, description = "Allowed: the app gets its own password", body = EmptyBody),
    (status = 409, description = "Signed in as someone else", body = ErrorBody)))]
fn connect_allow() {}

#[utoipa::path(get, path = "/api/admin/users", tag = "admin", responses((status = 200, body = Vec<User>)))]
fn list_users() {}
#[utoipa::path(post, path = "/api/admin/users", tag = "admin", request_body = CreateUserReq, responses(
    (status = 200, body = User), (status = 409, description = "That name is taken", body = ErrorBody)))]
fn create_user() {}
#[utoipa::path(delete, path = "/api/admin/users/{id}", tag = "admin", params(("id" = i64, Path)), responses(
    (status = 200, body = EmptyBody)))]
fn delete_user() {}
#[utoipa::path(post, path = "/api/admin/users/{id}/password", tag = "admin", params(("id" = i64, Path)),
    request_body = SetPasswordReq, responses((status = 200, body = EmptyBody)))]
fn set_user_password() {}

#[utoipa::path(get, path = "/api/connections", tag = "connections", responses((status = 200, body = Vec<ConnectionView>)))]
fn list_connections() {}
#[utoipa::path(post, path = "/api/connections", tag = "connections", request_body = UpsertReq, responses(
    (status = 200, body = ConnectionView), (status = 409, body = ErrorBody)))]
fn create_connection() {}
#[utoipa::path(post, path = "/api/connections/test", tag = "connections", request_body = TestReq, responses(
    (status = 200, description = "Whether the storage can be reached", body = ConnectionTestBody)))]
fn test_connection() {}
#[utoipa::path(get, path = "/api/connections/{id}", tag = "connections", params(("id" = i64, Path)), responses(
    (status = 200, body = ConnectionView)))]
fn get_connection() {}
#[utoipa::path(put, path = "/api/connections/{id}", tag = "connections", params(("id" = i64, Path)),
    request_body = UpsertReq, responses((status = 200, body = ConnectionView), (status = 409, body = ErrorBody)))]
fn update_connection() {}
#[utoipa::path(delete, path = "/api/connections/{id}", tag = "connections", params(("id" = i64, Path),
    ("purge_trash" = Option<bool>, Query, description = "Also purge the trashed items that came from it")), responses(
    (status = 200, body = ConnectionDeletedBody), (status = 409, description = "Still in use", body = ErrorBody)))]
fn delete_connection() {}
#[utoipa::path(post, path = "/api/connections/{id}/probe", tag = "connections", params(("id" = i64, Path)), responses(
    (status = 200, body = ConnectionView)))]
fn probe_connection() {}

#[utoipa::path(get, path = "/api/mounts", tag = "mounts", responses((status = 200, body = Vec<Mount>)))]
fn list_mounts() {}
#[utoipa::path(post, path = "/api/mounts", tag = "mounts", request_body = MountInput, responses(
    (status = 200, body = MountCreatedBody), (status = 409, body = ErrorBody), (status = 503, body = ErrorBody)))]
fn create_mount() {}
#[utoipa::path(delete, path = "/api/mounts/{id}", tag = "mounts", params(("id" = i64, Path)), responses(
    (status = 200, body = EmptyBody), (status = 409, body = ErrorBody)))]
fn delete_mount() {}
#[utoipa::path(post, path = "/api/mounts/{id}/scan", tag = "mounts", params(("id" = i64, Path)), responses(
    (status = 200, body = ScanBody), (status = 503, body = ErrorBody)))]
fn scan_mount() {}

#[utoipa::path(get, path = "/api/files/list", tag = "files",
    params(("path" = Option<String>, Query, description = "Folder ('' = home)")),
    responses((status = 200, body = ListingBody), (status = 503, description = "The storage is offline", body = ErrorBody)))]
fn list_files() {}
#[utoipa::path(get, path = "/api/files/stat", tag = "files", params(("path" = Option<String>, Query)), responses(
    (status = 200, body = StatBody), (status = 503, body = ErrorBody)))]
fn stat_file() {}
#[utoipa::path(get, path = "/api/files/content", tag = "files",
    params(("path" = Option<String>, Query), ("download" = Option<String>, Query, description = "1: as an attachment"),
        ("Range" = Option<String>, Header, description = "One byte range (bytes=a-b, a-, -n)"),
        ("If-Range" = Option<String>, Header), ("If-None-Match" = Option<String>, Header)),
    responses((status = 409, description = "The file changed while being read", body = ErrorBody), 
        (status = 200, description = "The file, as its sniffed type", content_type = "*/*", body = Binary),
        (status = 206, description = "A byte range", content_type = "*/*", body = Binary),
        (status = 304, description = "Not modified"),
        (status = 416, description = "Range not satisfiable"),
        (status = 503, body = ErrorBody)))]
fn get_content() {}
#[utoipa::path(put, path = "/api/files/content", tag = "files",
    params(("path" = Option<String>, Query),
        ("If-Match" = Option<String>, Header, description = "The version being replaced"),
        ("If-None-Match" = Option<String>, Header, description = "*: create only"),
        ("X-Strata-Base-Hash" = Option<String>, Header, description = "BLAKE3 of the bytes being replaced (raw folders)")),
    request_body(content = Binary, content_type = "application/octet-stream"),
    responses(
        (status = 200, body = SavedBody),
        (status = 409, body = ErrorBody),
        (status = 412, description = "Changed by someone else", body = ErrorBody),
        (status = 413, description = "Too large to edit here", body = ErrorBody),
        (status = 428, description = "A precondition header is missing", body = ErrorBody),
        (status = 503, body = ErrorBody)))]
fn put_content() {}
#[utoipa::path(get, path = "/api/files/thumb", tag = "files",
    params(("path" = String, Query),
        ("tier" = Option<String>, Query, description = "Preview tier: `s` (grid tiles: short edge 320 px) or `m` (viewer: fits 2048 px). Images and camera RAW files."),
        ("size" = Option<u32>, Query, description = "Older form of `tier`: up to 512 is `s`, larger is `m`"),
        ("v" = Option<String>, Query, description = "The file's ETag from its listing; when current, the response is cacheable for good")),
    responses((status = 200, content_type = "image/webp", body = Binary), (status = 304, description = "Not modified"),
        (status = 503, body = ErrorBody)))]
fn thumbnail() {}
#[utoipa::path(get, path = "/api/files/placeholders", tag = "files",
    params(("path" = String, Query, description = "A folder")),
    responses((status = 200, description = "Placeholders of the folder's images that have one; never makes previews", body = PlaceholdersBody),
        (status = 304, description = "Not modified"), (status = 404, body = ErrorBody), (status = 503, body = ErrorBody)))]
fn placeholders() {}
#[utoipa::path(get, path = "/api/files/image", tag = "files", params(("path" = Option<String>, Query)), responses((status = 409, description = "The file changed while being read", body = ErrorBody), 
    (status = 200, description = "The file, as an image (SVG too)", content_type = "image/*", body = Binary),
    (status = 304, description = "Not modified"), (status = 503, body = ErrorBody)))]
fn get_image() {}
#[utoipa::path(post, path = "/api/files/mkdir", tag = "files", request_body = PathBody, responses(
    (status = 200, body = PathResultBody), (status = 409, body = ErrorBody), (status = 503, body = ErrorBody)))]
fn mkdir() {}
#[utoipa::path(post, path = "/api/files/move", tag = "files", request_body = FromTo, responses(
    (status = 200, body = PathResultBody), (status = 409, body = ErrorBody), (status = 503, body = ErrorBody)))]
fn move_file() {}
#[utoipa::path(post, path = "/api/files/copy", tag = "files", request_body = FromTo, responses(
    (status = 200, body = PathResultBody), (status = 409, body = ErrorBody), (status = 503, body = ErrorBody)))]
fn copy_file() {}
#[utoipa::path(post, path = "/api/files/delete", tag = "files", request_body = DeleteBody, responses((status = 409, description = "A folder holds mount points, or the folder is busy", body = ErrorBody), 
    (status = 200, body = DeletedBody), (status = 503, body = ErrorBody)))]
fn delete_files() {}
#[utoipa::path(get, path = "/api/trash", tag = "trash",
    params(("limit" = Option<i64>, Query), ("before" = Option<i64>, Query, description = "Items older than this id")),
    responses((status = 200, body = TrashListBody)))]
fn list_trash() {}
#[utoipa::path(post, path = "/api/trash/{id}/restore", tag = "trash", params(("id" = i64, Path)), responses(
    (status = 200, description = "Where it came back", body = PathResultBody), (status = 404, body = ErrorBody),
    (status = 409, description = "Not mounted any more, covered by a mount, or the name can't be used", body = ErrorBody),
    (status = 503, body = ErrorBody)))]
fn restore_trash_item() {}
#[utoipa::path(delete, path = "/api/trash/{id}", tag = "trash", params(("id" = i64, Path)), responses(
    (status = 200, body = EmptyBody), (status = 404, body = ErrorBody), (status = 503, body = ErrorBody)))]
fn purge_trash_item() {}
#[utoipa::path(post, path = "/api/trash/empty", tag = "trash", responses(
    (status = 200, body = PurgedBody), (status = 409, body = ErrorBody)))]
fn empty_trash() {}
#[utoipa::path(get, path = "/api/files/versions", tag = "versions",
    params(("path" = String, Query)),
    responses((status = 200, body = VersionsBody), (status = 400, description = "A folder", body = ErrorBody),
        (status = 404, body = ErrorBody), (status = 503, body = ErrorBody)))]
fn list_versions() {}
#[utoipa::path(get, path = "/api/files/versions/{id}/content", tag = "versions",
    params(("id" = String, Path, description = "A number (Strata's), snap:<set>:<name> or s3:<version id>"), ("path" = String, Query), ("download" = Option<String>, Query, description = "1: as an attachment"),
        ("Range" = Option<String>, Header, description = "One byte range (bytes=a-b, a-, -n)"),
        ("If-Range" = Option<String>, Header), ("If-None-Match" = Option<String>, Header)),
    responses((status = 200, description = "The version's bytes, as their sniffed type", content_type = "*/*", body = Binary),
        (status = 206, description = "A byte range", content_type = "*/*", body = Binary),
        (status = 304, description = "Not modified"),
        (status = 404, body = ErrorBody),
        (status = 416, description = "Range not satisfiable"),
        (status = 503, body = ErrorBody)))]
fn get_version_content() {}
#[utoipa::path(post, path = "/api/files/versions/{id}/restore", tag = "versions",
    params(("id" = String, Path, description = "A number (Strata's), snap:<set>:<name> or s3:<version id>"), ("path" = String, Query),
        ("If-Match" = Option<String>, Header, description = "Only if the file is still at this version (`*`: as long as it is there). On storage whose dates can miss a change, refused (412) unless X-Strata-Base-Hash is sent too"),
        ("X-Strata-Base-Hash" = Option<String>, Header, description = "BLAKE3 of the bytes being replaced (raw folders)")),
    responses((status = 200, description = "The file's new version. Strata's own versions and versioned buckets keep the content it replaced; a snapshot restore doesn't", body = SavedBody),
        (status = 400, body = ErrorBody),
        (status = 403, description = "Read-only storage", body = ErrorBody), (status = 404, body = ErrorBody),
        (status = 409, body = ErrorBody), (status = 412, body = ErrorBody), (status = 503, body = ErrorBody)))]
fn restore_version() {}
#[utoipa::path(delete, path = "/api/files/versions/{id}", tag = "versions",
    params(("id" = String, Path, description = "A number (Strata's), snap:<set>:<name> or s3:<version id>"), ("path" = String, Query)),
    responses((status = 200, body = EmptyBody),
        (status = 400, description = "A version the storage keeps (only Strata's own can be removed)", body = ErrorBody),
        (status = 403, description = "Read-only storage", body = ErrorBody),
        (status = 404, body = ErrorBody), (status = 503, body = ErrorBody)))]
fn delete_version() {}
#[utoipa::path(get, path = "/api/search", tag = "files",
    params(("q" = String, Query), ("limit" = Option<i64>, Query)), responses((status = 200, body = SearchBody)))]
fn search() {}

#[utoipa::path(post, path = "/api/uploads", tag = "uploads", request_body = UploadInput, responses(
    (status = 200, body = UploadCreatedBody), (status = 409, body = ErrorBody), (status = 503, body = ErrorBody)))]
fn create_upload() {}
#[utoipa::path(get, path = "/api/uploads/{id}", tag = "uploads", params(("id" = String, Path)), responses(
    (status = 200, body = UploadStatusBody), (status = 503, body = ErrorBody)))]
fn upload_status() {}
#[utoipa::path(delete, path = "/api/uploads/{id}", tag = "uploads", params(("id" = String, Path)), responses(
    (status = 200, body = EmptyBody)))]
fn cancel_upload() {}
#[utoipa::path(put, path = "/api/uploads/{id}/chunks/{hash}", tag = "uploads",
    params(("id" = String, Path), ("hash" = String, Path, description = "BLAKE3 of the chunk (hex)")),
    request_body(content = Binary, content_type = "application/octet-stream"),
    responses((status = 200, body = EmptyBody), (status = 413, description = "Larger than a chunk can be", body = ErrorBody),
        (status = 503, body = ErrorBody)))]
fn put_chunk() {}
#[utoipa::path(post, path = "/api/uploads/{id}/commit", tag = "uploads", params(("id" = String, Path)), request_body = Option<CommitReq>, responses(
    (status = 200, body = CommittedBody), (status = 409, description = "Chunks missing, the folder changed, or the name is taken (`code: \"exists\"`)", body = ErrorBody),
    (status = 503, body = ErrorBody)))]
fn commit_upload() {}

#[utoipa::path(get, path = "/api/changes", tag = "changes",
    params(("cursor" = Option<String>, Query), ("limit" = Option<i64>, Query)),
    responses((status = 200, body = ChangesBody), (status = 410, description = "Cursor too old: resync", body = ResyncBody)))]
fn changes() {}
#[utoipa::path(get, path = "/api/ws", tag = "changes", responses(
    (status = 101, description = "WebSocket: change notifications (cursor, health)")))]
fn websocket() {}

#[utoipa::path(get, path = "/api/shares", tag = "shares", responses((status = 200, body = Vec<Share>)))]
fn list_shares() {}
#[utoipa::path(post, path = "/api/shares", tag = "shares", request_body = ShareInput, responses(
    (status = 200, body = Share), (status = 503, body = ErrorBody)))]
fn create_share() {}
#[utoipa::path(delete, path = "/api/shares/{id}", tag = "shares", params(("id" = i64, Path)), responses(
    (status = 200, body = EmptyBody)))]
fn delete_share() {}

#[utoipa::path(get, path = "/api/public/{token}", tag = "public",
    params(("token" = String, Path), ("path" = Option<String>, Query), ("k" = Option<String>, Query)),
    responses((status = 200, body = ShareInfoBody), (status = 503, body = ErrorBody)))]
fn share_info() {}
#[utoipa::path(post, path = "/api/public/{token}/unlock", tag = "public", params(("token" = String, Path)),
    request_body = UnlockReq, responses((status = 200, body = UnlockBody)))]
fn unlock_share() {}
#[utoipa::path(get, path = "/api/public/{token}/content", tag = "public",
    params(("token" = String, Path), ("path" = Option<String>, Query), ("k" = Option<String>, Query),
        ("download" = Option<String>, Query), ("Range" = Option<String>, Header)),
    responses((status = 409, description = "The file changed while being read", body = ErrorBody), (status = 401, description = "A password-protected share without its key", body = ErrorBody), (status = 200, content_type = "*/*", body = Binary),
        (status = 206, content_type = "*/*", body = Binary),
        (status = 304, description = "Not modified"), (status = 416, description = "Range not satisfiable"),
        (status = 503, body = ErrorBody)))]
fn share_content() {}
#[utoipa::path(get, path = "/api/public/{token}/thumb", tag = "public",
    params(("token" = String, Path), ("path" = Option<String>, Query), ("k" = Option<String>, Query),
        ("tier" = Option<String>, Query, description = "`s` or `m`, as for /api/files/thumb"), ("size" = Option<u32>, Query), ("v" = Option<String>, Query)),
    responses((status = 401, description = "A password-protected share without its key", body = ErrorBody), (status = 200, content_type = "image/webp", body = Binary), (status = 304, description = "Not modified"),
        (status = 503, body = ErrorBody)))]
fn share_thumb() {}
#[utoipa::path(get, path = "/api/public/{token}/image", tag = "public",
    params(("token" = String, Path), ("path" = Option<String>, Query), ("k" = Option<String>, Query)),
    responses((status = 409, description = "The file changed while being read", body = ErrorBody), (status = 401, description = "A password-protected share without its key", body = ErrorBody), (status = 200, content_type = "image/*", body = Binary), (status = 304, description = "Not modified"),
        (status = 503, body = ErrorBody)))]
fn share_image() {}

stub!();

/// Operations anyone may call (no session).
const PUBLIC: &[&str] = &[
    "healthz",
    "health",
    "openapi_json",
    "login",
    "logout",
    "share_info",
    "unlock_share",
    "share_content",
    "share_thumb",
    "share_image",
];

/// Shared answers, security and links, added to every operation.
struct Defaults;

impl Modify for Defaults {
    fn modify(&self, doc: &mut Doc) {
        let comps = doc.components.get_or_insert_with(Default::default);
        comps.add_security_scheme(
            "bearer",
            SecurityScheme::Http(
                HttpBuilder::new()
                    .scheme(HttpAuthScheme::Bearer)
                    .description(Some("The token from /api/auth/login"))
                    .build(),
            ),
        );
        comps.add_security_scheme(
            "session",
            SecurityScheme::ApiKey(ApiKey::Cookie(ApiKeyValue::with_description(
                "strata_session",
                "The session cookie. Requests other than GET/HEAD must also send an `X-Strata` header (any value): browsers can't add it cross-site.",
            ))),
        );
        let error = |desc: &str| {
            ResponseBuilder::new()
                .description(desc)
                .content(
                    "application/json",
                    ContentBuilder::new()
                        .schema(Some(RefOr::Ref(utoipa::openapi::Ref::from_schema_name(
                            "ErrorBody",
                        ))))
                        .build(),
                )
                .build()
        };
        for (path, item) in doc.paths.paths.iter_mut() {
            for (method, op) in [
                ("get", item.get.as_mut()),
                ("put", item.put.as_mut()),
                ("post", item.post.as_mut()),
                ("delete", item.delete.as_mut()),
            ] {
                let Some(op) = op else { continue };
                let id = op.operation_id.clone().unwrap_or_default();
                let public = PUBLIC.contains(&id.as_str());
                if public {
                    op.security = Some(vec![]);
                } else {
                    op.security = Some(vec![
                        SecurityRequirement::new("bearer", Vec::<String>::new()),
                        SecurityRequirement::new("session", Vec::<String>::new()),
                    ]);
                }
                let has_body = op.request_body.is_some();
                let r = &mut op.responses.responses;
                let mut add = |code: &str, desc: &str| {
                    r.entry(code.to_string())
                        .or_insert_with(|| RefOr::T(error(desc)));
                };
                add("400", "Bad request (a parameter or the body)");
                if !public {
                    add("401", "Not signed in");
                }
                // (Storage can refuse too, on any operation that touches it.)
                add(
                    "403",
                    "Not allowed (or a cookie request without X-Strata, or a read-only folder or storage)",
                );
                add("404", "Not found");
                add("409", "In conflict with what is there");
                if has_body {
                    add("413", "The body is too large");
                    add("415", "The body has the wrong content type");
                    add("422", "The body doesn't match the schema");
                }
                add("500", "Internal error (details are only logged)");
                let _ = (path, method);
                links(&id, op);
            }
        }
    }
}

/// Create, then get, then delete: what an id from a create can be used for.
fn links(id: &str, op: &mut Operation) {
    let follow: &[(&str, &[&str])] = &[
        ("create_user", &["delete_user", "set_user_password"]),
        (
            "create_connection",
            &[
                "get_connection",
                "update_connection",
                "probe_connection",
                "delete_connection",
            ],
        ),
        ("create_mount", &["scan_mount", "delete_mount"]),
        (
            "create_upload",
            &["upload_status", "commit_upload", "cancel_upload"],
        ),
        ("create_share", &["delete_share"]),
    ];
    let Some((_, targets)) = follow.iter().find(|(f, _)| *f == id) else {
        return;
    };
    let Some(RefOr::T(resp)) = op.responses.responses.get_mut("200") else {
        return;
    };
    for t in *targets {
        resp.links.insert(
            t.to_string(),
            RefOr::T(
                LinkBuilder::new()
                    .operation_id(*t)
                    .parameter("id", "$response.body#/id")
                    .build(),
            ),
        );
    }
}

#[derive(OpenApi)]
#[openapi(
    info(title = "Strata API", description = "The HTTP API of Strata, a self-hosted file cloud.", license(name = "AGPL-3.0-or-later")),
    paths(
        healthz, health, openapi_json,
        login, logout, me, change_password, list_app_passwords, create_app_password, delete_app_password, connect_info, connect_allow,
        list_users, create_user, delete_user, set_user_password,
        list_connections, create_connection, test_connection, get_connection, update_connection, delete_connection, probe_connection,
        list_mounts, create_mount, delete_mount, scan_mount,
        list_files, stat_file, get_content, put_content, thumbnail, placeholders, get_image, mkdir, move_file, copy_file, delete_files, search,
        list_trash, restore_trash_item, purge_trash_item, empty_trash,
        list_versions, get_version_content, restore_version, delete_version,
        create_upload, upload_status, cancel_upload, put_chunk, commit_upload,
        changes, websocket,
        list_shares, create_share, delete_share,
        share_info, unlock_share, share_content, share_thumb, share_image,
    ),
    components(schemas(ErrorBody, ChunkSpec)),
    modifiers(&Defaults),
    tags(
        (name = "health"), (name = "auth"), (name = "admin", description = "Administrators only"),
        (name = "connections", description = "Storage connections"), (name = "mounts"), (name = "files"),
        (name = "trash", description = "Deleted items, kept for a while"),
        (name = "versions", description = "Earlier contents of files: kept by Strata on hashed storage (across renames, moves within the same storage and the trash), or by the storage itself on raw folders (btrfs/ZFS snapshots, S3 object versions; read-only)"),
        (name = "uploads", description = "Resumable, chunked uploads"), (name = "changes"), (name = "shares"),
        (name = "public", description = "Share links (no session)"),
    )
)]
pub struct ApiDoc;

/// The document as served and as committed (stable, pretty JSON).
pub fn json() -> String {
    let mut v = serde_json::to_value(ApiDoc::openapi()).expect("the spec serializes");
    nullable_is_required(&mut v);
    camel_case_links(&mut v);
    serde_json::to_string_pretty(&v).expect("the spec serializes") + "\n"
}

/// Answers whose optional keys are left out, not sent as null.
const SPARSE: &[&str] = &[
    "ShareInfoBody",
    "ConnectionTestBody",
    "ScanBody",
    "HealthBody",
];

/// utoipa 5 writes link fields in snake_case (`operation_id`); OpenAPI
/// says camelCase.
fn camel_case_links(v: &mut serde_json::Value) {
    for item in v["paths"]
        .as_object_mut()
        .into_iter()
        .flat_map(|p| p.values_mut())
    {
        for op in item
            .as_object_mut()
            .into_iter()
            .flat_map(|o| o.values_mut())
        {
            for resp in op["responses"]
                .as_object_mut()
                .into_iter()
                .flat_map(|r| r.values_mut())
            {
                for link in resp
                    .get_mut("links")
                    .and_then(|l| l.as_object_mut())
                    .into_iter()
                    .flat_map(|l| l.values_mut())
                {
                    let Some(l) = link.as_object_mut() else {
                        continue;
                    };
                    for (from, to) in [
                        ("operation_id", "operationId"),
                        ("operation_ref", "operationRef"),
                        ("request_body", "requestBody"),
                    ] {
                        if let Some(x) = l.remove(from) {
                            l.insert(to.to_string(), x);
                        }
                    }
                }
            }
        }
    }
}

/// In what the server sends, an `Option` field is always there (as null
/// when empty), so in response schemas it is required (and nullable). What
/// clients send (request bodies, and the schemas they use) stays optional.
fn nullable_is_required(v: &mut serde_json::Value) {
    use serde_json::Value;
    fn refs(v: &Value, out: &mut Vec<String>) {
        match v {
            Value::Object(m) => {
                if let Some(Value::String(r)) = m.get("$ref") {
                    out.push(r.trim_start_matches("#/components/schemas/").to_string());
                }
                m.values().for_each(|x| refs(x, out));
            }
            Value::Array(a) => a.iter().for_each(|x| refs(x, out)),
            _ => {}
        }
    }
    // Schemas reachable from request bodies.
    let mut input = Vec::new();
    for item in v["paths"].as_object().into_iter().flat_map(|p| p.values()) {
        for op in item.as_object().into_iter().flat_map(|o| o.values()) {
            refs(&op["requestBody"], &mut input);
        }
    }
    let mut i = 0;
    while i < input.len() {
        let mut more = Vec::new();
        refs(&v["components"]["schemas"][&input[i]], &mut more);
        for m in more {
            if !input.contains(&m) {
                input.push(m);
            }
        }
        i += 1;
    }
    let Some(schemas) = v["components"]["schemas"].as_object_mut() else {
        return;
    };
    for (name, schema) in schemas.iter_mut() {
        if input.contains(name) {
            continue;
        }
        let Some(props) = schema
            .get("properties")
            .and_then(|p| p.as_object())
            .cloned()
        else {
            continue;
        };
        let nullable = |p: &Value| {
            p["type"]
                .as_array()
                .is_some_and(|t| t.iter().any(|x| x == "null"))
                || p["oneOf"]
                    .as_array()
                    .is_some_and(|o| o.iter().any(|x| x["type"] == "null"))
        };
        let required = schema
            .as_object_mut()
            .unwrap()
            .entry("required")
            .or_insert_with(|| Value::Array(vec![]));
        for (k, p) in props {
            // (Left out when there is nothing to say: Capabilities.fs_type
            // when unknown, ErrorBody.etag but on a 412, ErrorBody.code and
            // details but for `exists`, ErrorBody.trash_ids but on a delete
            // that failed part-way.)
            let omitted = (name == "Capabilities" && k == "fs_type")
                || (name == "ErrorBody"
                    && ["etag", "code", "details", "trash_ids"].contains(&k.as_str()))
                || SPARSE.contains(&name.as_str());
            if nullable(&p) && !omitted && !required.as_array().unwrap().iter().any(|r| r == &k) {
                required.as_array_mut().unwrap().push(Value::String(k));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SNAPSHOT: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../api/openapi.json");

    /// The committed snapshot is the generated spec (rewrite it with
    /// `UPDATE_OPENAPI=1 cargo test -p strata-server openapi`).
    #[test]
    fn snapshot_is_current() {
        let now = json();
        if std::env::var_os("UPDATE_OPENAPI").is_some() {
            std::fs::write(SNAPSHOT, &now).unwrap();
        }
        let saved = std::fs::read_to_string(SNAPSHOT).unwrap_or_default();
        assert!(
            saved == now,
            "api/openapi.json is out of date: run UPDATE_OPENAPI=1 cargo test -p strata-server openapi"
        );
    }

    /// Every route the router serves, with each of its methods, is
    /// documented, and nothing else is.
    #[test]
    fn every_route_is_documented() {
        // The `.route("path", get(..).post(..))` calls in routes.rs (not
        // in comments).
        let code: String = include_str!("routes.rs")
            .lines()
            .filter(|l| !l.trim_start().starts_with("//"))
            .collect::<Vec<_>>()
            .join("\n");
        let mut routes = Vec::new();
        let parts: Vec<&str> = code.split(".route(").skip(1).collect();
        for part in parts {
            let start = part.find('"').unwrap() + 1;
            let end = start + part[start..].find('"').unwrap();
            let p = &part[start..end];
            let path = if p == "/healthz" {
                p.to_string()
            } else {
                format!("/api{p}")
            };
            let handlers = &part[end..];
            for m in ["get", "put", "post", "delete"] {
                // `get(`, `.post(` or `routing::delete(`, as a whole word.
                let called = handlers.match_indices(&format!("{m}(")).any(|(k, _)| {
                    k == 0 || !handlers[..k].ends_with(|c: char| c.is_alphanumeric() || c == '_')
                });
                if called {
                    routes.push(format!("{} {path}", m.to_uppercase()));
                }
            }
        }
        routes.sort();
        routes.dedup();
        let doc = ApiDoc::openapi();
        let mut documented = Vec::new();
        for (path, item) in &doc.paths.paths {
            for (m, op) in [
                ("GET", &item.get),
                ("PUT", &item.put),
                ("POST", &item.post),
                ("DELETE", &item.delete),
            ] {
                if op.is_some() {
                    documented.push(format!("{m} {path}"));
                }
            }
        }
        documented.sort();
        assert_eq!(routes, documented);
    }

    /// Every operation documents at least one 4xx answer (with a schema).
    #[test]
    fn every_operation_documents_a_client_error() {
        let doc = ApiDoc::openapi();
        let mut missing = Vec::new();
        for (path, item) in &doc.paths.paths {
            for (m, op) in [
                ("get", &item.get),
                ("put", &item.put),
                ("post", &item.post),
                ("delete", &item.delete),
            ] {
                let Some(op) = op else { continue };
                if !op.responses.responses.keys().any(|k| k.starts_with('4')) {
                    missing.push(format!("{m} {path}"));
                }
            }
        }
        assert!(missing.is_empty(), "no 4xx documented: {missing:?}");
    }

    /// No example or default in the spec looks like a real secret.
    #[test]
    fn no_secrets_in_examples() {
        let s = json();
        for bad in ["AKIA", "-----BEGIN", "password123", "minioadmin"] {
            assert!(!s.contains(bad), "{bad} in the spec");
        }
    }
}
