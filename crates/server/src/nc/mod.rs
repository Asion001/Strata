//! The files-only Nextcloud-compatible API the official phone apps talk
//! to: sign-in, server status, OCS, WebDAV and previews. Wire formats are in
//! `strata-nc-compat`.
//!
//! Every route takes HTTP Basic with an **app password** only (never the
//! account's own password, nor the web app's session cookie), so these
//! paths can be reachable where the web app sits behind an identity proxy.

mod dav;
mod login;
mod ocs;
pub mod parts;
mod preview;
mod search;
mod trashbin;
mod write;

use axum::Router;
use axum::extract::FromRequestParts;
use axum::http::header::{AUTHORIZATION, CACHE_CONTROL, HOST, USER_AGENT, WWW_AUTHENTICATE};
use axum::http::request::Parts;
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::response::Response;
use axum::routing::{any, delete, get, post};
use base64::Engine;
use tower_http::set_header::SetResponseHeaderLayer;

use crate::app_passwords;
use crate::auth::User;
use crate::error::ApiError;
use crate::state::AppState;

/// The server version told to the apps: they warn about, or refuse,
/// versions no longer maintained upstream, and pick features by it.
const VERSION: (u32, u32, u32) = (34, 0, 0);

pub fn router() -> Router<AppState> {
    let mut r = Router::new()
        .route("/status.php", get(login::status))
        // (How the Android app tells the internet from a captive portal.)
        .route("/index.php/204", get(|| async { StatusCode::NO_CONTENT }))
        .route("/login/v2/flow/{token}", get(login::flow));
    // (Both with and without the front controller's name in the path.)
    for base in ["", "/index.php"] {
        r = r
            .route(&format!("{base}/login/v2"), post(login::start))
            .route(&format!("{base}/login/v2/poll"), post(login::poll));
    }
    for v in ["v1", "v2"] {
        let base = format!("/ocs/{v}.php");
        r = r
            .route(
                &format!("{base}/cloud/capabilities"),
                get(ocs::capabilities),
            )
            .route(&format!("{base}/cloud/user"), get(ocs::me))
            .route(&format!("{base}/cloud/users/{{id}}"), get(ocs::user))
            .route(
                &format!("{base}/core/apppassword"),
                delete(ocs::delete_app_password),
            )
            .route(
                &format!("{base}/core/getapppassword"),
                get(ocs::get_app_password),
            )
            .route(&format!("{base}/{{*rest}}"), any(ocs::unknown));
    }
    r = r
        .route("/remote.php/{*rest}", any(dav::handle))
        .route("/index.php/core/preview", get(preview::get))
        .route("/index.php/core/preview.png", get(preview::get))
        .route(
            "/index.php/apps/files/api/v1/thumbnail/{x}/{y}/{*file}",
            get(preview::thumbnail),
        );
    // Anything else of theirs is simply not here (never the web app's page,
    // which the fallback would answer with).
    for p in ["/index.php", "/public.php", "/ocs"] {
        r = r.route(
            &format!("{p}/{{*rest}}"),
            any(|| async { StatusCode::NOT_FOUND }),
        );
    }
    r.layer(SetResponseHeaderLayer::if_not_present(
        CACHE_CONTROL,
        HeaderValue::from_static("no-store"),
    ))
}

/// The user an app signed in as, and its app password's id.
pub struct NcUser(pub User, pub i64);

impl FromRequestParts<AppState> for NcUser {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, st: &AppState) -> Result<Self, ApiError> {
        let (name, password) = basic(&parts.headers).ok_or(ApiError::Unauthorized)?;
        let client = || {
            let ua = parts.headers.get(USER_AGENT);
            app_passwords::client_name(ua.and_then(|v| v.to_str().ok()).unwrap_or(""))
        };
        app_passwords::verify(st, &name, &password, client)
            .await?
            .map(|(u, id)| NcUser(u, id))
            .ok_or(ApiError::Unauthorized)
    }
}

/// The name and password of an `Authorization: Basic` header.
fn basic(headers: &HeaderMap) -> Option<(String, String)> {
    let v = headers.get(AUTHORIZATION)?.to_str().ok()?;
    let (scheme, value) = v.split_once(' ')?;
    if !scheme.eq_ignore_ascii_case("basic") {
        return None;
    }
    let raw = base64::engine::general_purpose::STANDARD
        .decode(value.trim())
        .ok()?;
    let text = String::from_utf8(raw).ok()?;
    let (name, password) = text.split_once(':')?;
    // (A NUL can't be in a name, nor be asked of the database.)
    (!name.contains('\0')).then(|| (name.to_string(), password.to_string()))
}

/// Ask for Basic with a 401, so an HTTP client offers its credentials.
fn challenge(resp: &mut Response) {
    resp.headers_mut().insert(
        WWW_AUTHENTICATE,
        HeaderValue::from_static("Basic realm=\"Strata\", charset=\"UTF-8\""),
    );
}

/// A header's value, the first of a list (a chain of proxies adds one each:
/// the first is what the client used).
fn first<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    let v = headers.get(name)?.to_str().ok()?;
    v.split(',').next().map(str::trim)
}

/// The server's own address as the client reached it (`https://host`): the
/// proxy's word for it if it says, else the Host it passed on.
pub(crate) fn base_url(st: &AppState, headers: &HeaderMap) -> Result<String, ApiError> {
    let host = first(headers, "x-forwarded-host")
        .or_else(|| first(headers, HOST.as_str()))
        .filter(|h| {
            !h.is_empty()
                && h.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b".-:[]_".contains(&b))
        })
        .ok_or_else(|| crate::error::bad("the host's name is missing or invalid"))?;
    // Secure cookies mean the site is served over https, whatever the last
    // proxy hop used; without them, that hop's word counts.
    let https = st.cfg.cookie_secure
        || first(headers, "x-forwarded-proto").is_some_and(|p| p.eq_ignore_ascii_case("https"));
    Ok(format!("{}://{host}", if https { "https" } else { "http" }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn auth(v: &str) -> Option<(String, String)> {
        let mut h = HeaderMap::new();
        h.insert(AUTHORIZATION, HeaderValue::from_str(v).unwrap());
        basic(&h)
    }

    #[test]
    fn basic_headers() {
        let ok = Some(("ann".to_string(), "p:w".to_string()));
        assert_eq!(auth("Basic YW5uOnA6dw=="), ok);
        assert_eq!(auth("basic  YW5uOnA6dw=="), ok);
        assert_eq!(auth("Bearer YW5uOnA6dw=="), None);
        assert_eq!(auth("Basic !!!"), None);
        assert_eq!(auth("Basic YW5u"), None); // no colon
        assert_eq!(auth("Basic /zp4"), None); // not UTF-8
        assert_eq!(auth("Basic YQBiOng="), None); // NUL in the name
        assert_eq!(auth("Basic"), None);
        assert_eq!(basic(&HeaderMap::new()), None);
    }
}
