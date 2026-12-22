//! Server status and Login Flow v2 (see `app_passwords`).

use axum::Json;
use axum::extract::{Path, Query, State};
use axum::http::header::USER_AGENT;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Redirect, Response};
use serde::Deserialize;
use serde_json::json;

use super::{VERSION, base_url};
use crate::app_passwords;
use crate::error::ApiResult;
use crate::state::AppState;

/// `GET /status.php`: what the apps ask first.
pub async fn status() -> Json<serde_json::Value> {
    let (a, b, c) = VERSION;
    Json(json!({
        "installed": true,
        "maintenance": false,
        "needsDbUpgrade": false,
        "version": format!("{a}.{b}.{c}.0"),
        "versionstring": format!("{a}.{b}.{c}"),
        "edition": "",
        "productname": "Strata",
        "extendedSupport": false,
    }))
}

/// `POST /index.php/login/v2`: an app starts a sign-in.
pub async fn start(State(st): State<AppState>, headers: HeaderMap) -> ApiResult<Response> {
    let base = base_url(&st, &headers)?;
    let ua = headers.get(USER_AGENT).and_then(|v| v.to_str().ok());
    let client = app_passwords::client_name(ua.unwrap_or(""));
    let (poll, flow) = app_passwords::start_flow(&st, &client).await?;
    Ok(Json(json!({
        "poll": { "token": poll, "endpoint": format!("{base}/login/v2/poll") },
        "login": format!("{base}/login/v2/flow/{flow}"),
    }))
    .into_response())
}

/// `GET /login/v2/flow/{token}`: the page the app opens for the user (the
/// web app's own, where they sign in and allow it).
pub async fn flow(Path(token): Path<String>) -> Response {
    // (Our tokens are hex; anything else never goes into an address.)
    if !token.bytes().all(|b| b.is_ascii_hexdigit()) {
        return StatusCode::NOT_FOUND.into_response();
    }
    Redirect::to(&format!("/connect?flow={token}")).into_response()
}

#[derive(Deserialize)]
pub struct Poll {
    #[serde(default)]
    token: String,
}

/// `POST /login/v2/poll`: 404 until the user allowed it, then the app
/// password, once. The token comes in the form body or the query.
pub async fn poll(
    State(st): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<Poll>,
    form: Result<axum::Form<Poll>, axum::extract::rejection::FormRejection>,
) -> ApiResult<Response> {
    let token = match form {
        Ok(f) if !f.0.token.is_empty() => f.0.token,
        _ => q.token,
    };
    let base = base_url(&st, &headers)?;
    Ok(match app_passwords::collect_flow(&st, &token).await? {
        Some((name, password)) => {
            Json(json!({ "server": base, "loginName": name, "appPassword": password }))
                .into_response()
        }
        None => (StatusCode::NOT_FOUND, Json(json!([]))).into_response(),
    })
}
