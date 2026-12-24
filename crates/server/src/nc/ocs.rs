//! The OCS endpoints the phone apps need: capabilities, the user, and
//! signing out.

use axum::extract::{FromRequestParts, Path, State};
use axum::http::header::{ACCEPT, AUTHORIZATION, CONTENT_TYPE};
use axum::http::request::Parts;
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use serde_json::{Value, json};
use strata_nc_compat::ocs::{Status, Version, body};

use super::{NcUser, VERSION, challenge};
use crate::app_passwords;
use crate::auth::User;
use crate::error::{ApiError, ApiResult};
use crate::state::AppState;

/// How a request wants its answer: v1 or v2, JSON or XML.
#[derive(Clone, Copy)]
pub struct Format {
    version: Version,
    json: bool,
}

impl FromRequestParts<AppState> for Format {
    type Rejection = std::convert::Infallible;

    async fn from_request_parts(parts: &mut Parts, _: &AppState) -> Result<Self, Self::Rejection> {
        let version = if parts.uri.path().starts_with("/ocs/v1.php") {
            Version::V1
        } else {
            Version::V2
        };
        let query = parts.uri.query().unwrap_or("");
        let json = match query.split('&').find_map(|p| p.strip_prefix("format=")) {
            Some(f) => f == "json",
            None => parts
                .headers
                .get(ACCEPT)
                .and_then(|a| a.to_str().ok())
                .is_some_and(|a| a.contains("application/json")),
        };
        Ok(Self { version, json })
    }
}

impl Format {
    fn answer(self, status: Status, message: &str, data: Value) -> Response {
        let http = StatusCode::from_u16(status.codes(self.version).0).unwrap_or_default();
        let text = body(self.version, status, message, data, self.json);
        let mut resp = (http, text).into_response();
        resp.headers_mut().insert(
            CONTENT_TYPE,
            HeaderValue::from_static(if self.json {
                "application/json; charset=utf-8"
            } else {
                "application/xml; charset=utf-8"
            }),
        );
        if status == Status::Unauthorized {
            challenge(&mut resp);
        }
        resp
    }

    /// An answer, or an error in the envelope too.
    fn finish(self, r: ApiResult<Value>) -> Response {
        match r {
            Ok(data) => self.answer(Status::Ok, "OK", data),
            Err(e) => {
                e.log_internal();
                let status = match e {
                    ApiError::Unauthorized => Status::Unauthorized,
                    ApiError::Forbidden => Status::Forbidden,
                    ApiError::NotFound => Status::NotFound,
                    _ => Status::Error,
                };
                self.answer(status, &e.public_message(), json!([]))
            }
        }
    }
}

type Auth = Result<NcUser, ApiError>;

/// What this server can do. The apps show or hide features by it, so only
/// what works is listed. Readable before signing in, like `status.php`.
pub async fn capabilities(
    State(st): State<AppState>,
    f: Format,
    headers: HeaderMap,
    auth: Auth,
) -> Response {
    // (Credentials that are wrong are still said to be wrong.)
    if let Err(e) = auth
        && headers.contains_key(AUTHORIZATION)
    {
        return f.finish(Err(e));
    }
    let (major, minor, micro) = VERSION;
    f.finish(Ok(json!({
        "version": {
            "major": major, "minor": minor, "micro": micro,
            "string": format!("{major}.{minor}.{micro}"),
            "edition": "", "extendedSupport": false,
        },
        "capabilities": {
            "core": { "pollinterval": 60, "webdav-root": "remote.php/webdav" },
            "dav": { "chunking": "1.0" },
            "files": {
                "bigfilechunking": true,
                // (Reverse proxies often stop at 100 MB.)
                "chunked_upload": { "max_size": 50 << 20, "max_parallel_count": 5 },
                "undelete": crate::trash::enabled(&st), "versioning": false,
                "comments": false, "blacklisted_files": [],
            },
            "files_sharing": {
                "api_enabled": false, "public": { "enabled": false }, "resharing": false,
            },
            "theming": {
                "name": "Strata", "slogan": "", "url": "",
                "color": "#0284c7", "color-text": "#ffffff", "color-element": "#0284c7",
            },
        },
    })))
}

async fn describe(st: &AppState, u: &User) -> ApiResult<Value> {
    // What is in their private folder (mounts have storage of their own).
    let used: i64 = sqlx::query_scalar(
        "SELECT COALESCE(sum(n.size), 0)::bigint FROM nodes n
         JOIN mounts m ON m.volume_id = n.volume_id
         WHERE m.owner_id = $1 AND m.path = '' AND NOT n.is_dir",
    )
    .bind(u.id)
    .fetch_one(&st.db)
    .await?;
    // (-3: no limit.)
    Ok(json!({
        "enabled": true,
        "id": u.username,
        "display-name": u.username,
        "displayname": u.username,
        "email": "", "phone": "", "address": "", "website": "", "twitter": "",
        "groups": [],
        "language": "en",
        "locale": "",
        "quota": { "free": -3, "used": used, "total": -3, "relative": 0, "quota": -3 },
    }))
}

pub async fn me(State(st): State<AppState>, f: Format, auth: Auth) -> Response {
    f.finish(match auth {
        Ok(NcUser(u, _)) => describe(&st, &u).await,
        Err(e) => Err(e),
    })
}

/// Only oneself (anyone else, there or not, is not found).
pub async fn user(
    State(st): State<AppState>,
    f: Format,
    auth: Auth,
    Path(id): Path<String>,
) -> Response {
    f.finish(match auth {
        Ok(NcUser(u, _)) if u.username == id => describe(&st, &u).await,
        Ok(_) => Err(ApiError::NotFound),
        Err(e) => Err(e),
    })
}

/// An app signing out: the app password it uses goes.
pub async fn delete_app_password(State(st): State<AppState>, f: Format, auth: Auth) -> Response {
    f.finish(match auth {
        Ok(NcUser(u, id)) => app_passwords::revoke(&st, u.id, id)
            .await
            .map(|()| json!([])),
        Err(e) => Err(e),
    })
}

/// An app asking for an app password in place of the account's own: it has
/// one already (nothing else signs in here), which this answer tells it.
pub async fn get_app_password(f: Format, auth: Auth) -> Response {
    f.finish(Err(auth.err().unwrap_or(ApiError::Forbidden)))
}

/// An endpoint Strata doesn't have.
pub async fn unknown(f: Format, auth: Auth) -> Response {
    f.finish(Err(auth.err().unwrap_or(ApiError::NotFound)))
}
