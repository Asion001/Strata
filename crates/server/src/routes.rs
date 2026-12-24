use axum::extract::DefaultBodyLimit;
use axum::http::{Extensions, HeaderMap, HeaderValue, StatusCode, Version, header};
use axum::routing::{get, post, put};
use axum::{Json, Router};
use serde_json::json;
use tower_http::compression::{CompressionLayer, Predicate};
use tower_http::services::{ServeDir, ServeFile};
use tower_http::set_header::SetResponseHeaderLayer;
use tower_http::trace::TraceLayer;

use crate::state::AppState;
use crate::{
    app_passwords, auth, connections, files, journal, mounts, previews, shares, trash, uploads,
    versions,
};

/// Marks a response that must not be compressed on the fly: file contents,
/// which are read in byte ranges (compressing would drop the Content-Length
/// that clients such as the PDF viewer need to fetch parts of a file).
#[derive(Clone, Copy)]
pub struct Uncompressed;

/// Liveness and readiness: 200 only when the database answers.
async fn healthz(
    axum::extract::State(st): axum::extract::State<AppState>,
) -> axum::response::Response {
    use axum::response::IntoResponse;
    match sqlx::query("SELECT 1").execute(&st.db).await {
        Ok(_) => Json(json!({ "ok": true, "version": env!("CARGO_PKG_VERSION") })).into_response(),
        Err(e) => {
            tracing::warn!("health check: database unavailable: {e}");
            (
                StatusCode::SERVICE_UNAVAILABLE,
                Json(json!({ "ok": false })),
            )
                .into_response()
        }
    }
}

/// The OpenAPI document (generated once).
async fn openapi_json() -> axum::response::Response {
    use axum::response::IntoResponse;
    static DOC: std::sync::LazyLock<String> = std::sync::LazyLock::new(crate::openapi::json);
    ([(header::CONTENT_TYPE, "application/json")], DOC.as_str()).into_response()
}

/// axum's own rejections (a body that isn't JSON, a bad query or path) are
/// plain text: answered as the API's JSON error instead, like every other.
async fn json_rejections(resp: axum::response::Response) -> axum::response::Response {
    let plain = resp
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|t| t.starts_with("text/plain"));
    if !resp.status().is_client_error() || !plain {
        return resp;
    }
    // (Only the body changes: status, headers and extensions stay.)
    let (mut parts, body) = resp.into_parts();
    let body = axum::body::to_bytes(body, 64 * 1024)
        .await
        .unwrap_or_default();
    let msg = String::from_utf8_lossy(&body).trim().to_string();
    let msg = if msg.is_empty() {
        parts.status.to_string()
    } else {
        msg
    };
    let json = serde_json::to_vec(&json!({ "error": msg })).unwrap_or_default();
    parts.headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/json"),
    );
    parts.headers.remove(header::CONTENT_LENGTH);
    axum::response::Response::from_parts(parts, axum::body::Body::from(json))
}

pub fn router(st: AppState) -> Router {
    let api = Router::new()
        .route("/health", get(healthz))
        .route("/v1/openapi.json", get(openapi_json))
        .route("/auth/login", post(auth::login))
        .route("/auth/logout", post(auth::logout))
        .route("/auth/me", get(auth::me))
        .route("/auth/password", post(auth::change_password))
        .route(
            "/app-passwords",
            get(app_passwords::list).post(app_passwords::create),
        )
        .route(
            "/app-passwords/{id}",
            axum::routing::delete(app_passwords::delete),
        )
        .route(
            "/connect/{flow}",
            get(app_passwords::flow_info).post(app_passwords::flow_allow),
        )
        .route(
            "/admin/users",
            get(auth::list_users).post(auth::admin_create_user),
        )
        .route(
            "/admin/users/{id}",
            axum::routing::delete(auth::admin_delete_user),
        )
        .route("/admin/users/{id}/password", post(auth::admin_set_password))
        .route(
            "/connections",
            get(connections::list).post(connections::create),
        )
        .route("/connections/test", post(connections::test))
        .route(
            "/connections/{id}",
            get(connections::get)
                .put(connections::update)
                .delete(connections::delete),
        )
        .route("/connections/{id}/probe", post(connections::probe))
        .route("/mounts", get(mounts::list).post(mounts::create))
        .route("/mounts/{id}", axum::routing::delete(mounts::delete))
        .route("/mounts/{id}/scan", post(mounts::scan))
        .route("/files/list", get(files::list))
        .route("/files/stat", get(files::stat))
        .route(
            "/files/content",
            get(files::content)
                .put(files::put_content)
                .layer(DefaultBodyLimit::max(files::MAX_EDIT_BYTES + 1)),
        )
        .route("/files/thumb", get(previews::get))
        .route("/files/placeholders", get(previews::placeholders))
        .route("/files/image", get(files::image))
        .route("/files/mkdir", post(files::mkdir))
        .route("/files/move", post(files::move_))
        .route("/files/copy", post(files::copy))
        .route("/files/delete", post(files::delete))
        .route("/files/versions", get(versions::list))
        .route(
            "/files/versions/{id}",
            axum::routing::delete(versions::delete),
        )
        .route("/files/versions/{id}/content", get(versions::content))
        .route("/files/versions/{id}/restore", post(versions::restore))
        .route("/search", get(files::search))
        .route("/uploads", post(uploads::create))
        .route(
            "/uploads/{id}",
            get(uploads::status).delete(uploads::cancel),
        )
        .route(
            "/uploads/{id}/chunks/{hash}",
            put(uploads::put_chunk).layer(DefaultBodyLimit::max(
                strata_storage::chunker::MAX_SIZE + 4096,
            )),
        )
        .route("/uploads/{id}/commit", post(uploads::commit))
        .route("/changes", get(journal::changes))
        .route("/ws", get(journal::ws))
        .route("/shares", get(shares::list).post(shares::create))
        .route("/shares/{id}", axum::routing::delete(shares::delete))
        .route("/trash", get(trash::list))
        .route("/trash/empty", post(trash::empty))
        .route("/trash/{id}", axum::routing::delete(trash::delete_one))
        .route("/trash/{id}/restore", post(trash::restore_one))
        .route("/public/{token}", get(shares::info))
        .route("/public/{token}/unlock", post(shares::unlock))
        .route("/public/{token}/content", get(shares::content))
        .route("/public/{token}/thumb", get(shares::thumb))
        .route("/public/{token}/image", get(shares::image))
        .fallback(|| async { crate::error::ApiError::NotFound })
        .layer(axum::middleware::map_response(json_rejections))
        .layer(SetResponseHeaderLayer::if_not_present(
            header::CACHE_CONTROL,
            HeaderValue::from_static("no-store"),
        ));

    let web = &st.cfg.web_dir;
    let index = web.join("index.html");
    let static_files = ServeDir::new(web)
        .precompressed_gzip()
        .fallback(ServeFile::new(&index));

    Router::new()
        .route(
            "/healthz",
            get(healthz).layer(SetResponseHeaderLayer::overriding(
                header::CACHE_CONTROL,
                HeaderValue::from_static("no-store"),
            )),
        )
        .nest("/api", api)
        .merge(crate::nc::router())
        .fallback_service(static_files)
        .layer(
            CompressionLayer::new().gzip(true).compress_when(
                tower_http::compression::predicate::SizeAbove::new(1024)
                    .and(tower_http::compression::predicate::NotForContentType::new(
                        "image/",
                    ))
                    .and(tower_http::compression::predicate::NotForContentType::new(
                        "video/",
                    ))
                    .and(tower_http::compression::predicate::NotForContentType::new(
                        "application/octet-stream",
                    ))
                    .and(|_: StatusCode, _: Version, _: &HeaderMap, x: &Extensions| {
                        x.get::<Uncompressed>().is_none()
                    }),
            ),
        )
        .layer(SetResponseHeaderLayer::if_not_present(
            header::HeaderName::from_static("x-frame-options"),
            HeaderValue::from_static("DENY"),
        ))
        .layer(SetResponseHeaderLayer::if_not_present(
            header::HeaderName::from_static("referrer-policy"),
            HeaderValue::from_static("same-origin"),
        ))
        .layer(TraceLayer::new_for_http())
        .with_state(st)
}
