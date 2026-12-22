//! App passwords (one per connected app, revocable on its own) and the
//! sign-in an app starts and the user allows in the browser.
//!
//! The app gets a poll token and a page to open. Knowing the page's token
//! only lets a signed-in user allow the app; only the poll token collects
//! the password, once.

use axum::Json;
use axum::extract::{Path, State};
use axum::http::HeaderMap;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::sync::LazyLock;

use crate::auth::{AuthUser, User, random_token, session_token, token_hash};
use crate::error::{ApiError, ApiResult, conflict};
use crate::state::AppState;

/// How long a started sign-in may take.
const FLOW_MINUTES: i64 = 20;

/// Signs page tokens. Made anew at each start: a restart only expires the
/// sign-ins not yet allowed.
static FLOW_KEY: LazyLock<[u8; 32]> = LazyLock::new(rand::random);

/// An app connected with its own password (never the password itself).
#[derive(Serialize, sqlx::FromRow, utoipa::ToSchema)]
pub struct AppPassword {
    pub id: i64,
    /// The app, as it named itself.
    pub name: String,
    pub created_at: DateTime<Utc>,
    /// To within a few minutes; null: never used.
    #[schema(nullable)]
    pub last_used_at: Option<DateTime<Utc>>,
}

/// An app's name for people, from its User-Agent.
pub fn client_name(user_agent: &str) -> String {
    let ua = user_agent.to_ascii_lowercase();
    if ua.contains("nextcloud-ios") {
        return "Nextcloud for iOS".into();
    }
    if ua.contains("nextcloud-android") {
        return "Nextcloud for Android".into();
    }
    if ua.contains("mirall") {
        return "Nextcloud for desktop".into();
    }
    let clean: String = user_agent
        .chars()
        .filter(|c| !c.is_control())
        .take(80)
        .collect();
    match clean.trim() {
        "" => "Unknown app".into(),
        s => s.into(),
    }
}

/// A sign-in an app has started, as its page token says it. Anyone can
/// start one, so nothing is stored (or can be crowded out) until a user
/// allows it: the token itself carries it, signed.
struct Flow {
    expires: DateTime<Utc>,
    poll_hash: Vec<u8>,
    client: String,
}

impl Flow {
    fn mac(signed: &[u8]) -> blake3::Hash {
        blake3::keyed_hash(&FLOW_KEY, signed)
    }

    /// hex(MAC, expiry, poll token's hash, client).
    fn token(&self) -> String {
        let mut b = self.expires.timestamp().to_be_bytes().to_vec();
        b.extend(&self.poll_hash);
        b.extend(self.client.as_bytes());
        hex::encode(Self::mac(&b).as_bytes()) + &hex::encode(b)
    }

    /// `None`: not one of ours, or expired.
    fn parse(token: &str) -> Option<Self> {
        let b = hex::decode(token).ok()?;
        let (mac, signed) = b.split_first_chunk::<32>()?;
        // (Compared in constant time.)
        if Self::mac(signed) != blake3::Hash::from_bytes(*mac) {
            return None;
        }
        let (expires, rest) = signed.split_first_chunk::<8>()?;
        let (poll_hash, client) = rest.split_at_checked(32)?;
        let flow = Self {
            expires: DateTime::from_timestamp(i64::from_be_bytes(*expires), 0)?,
            poll_hash: poll_hash.to_vec(),
            client: String::from_utf8(client.to_vec()).ok()?,
        };
        (flow.expires > Utc::now()).then_some(flow)
    }
}

/// Start a sign-in for `client`: (poll token, page token).
pub fn start_flow(client: String) -> (String, String) {
    let poll = random_token(48);
    let flow = Flow {
        expires: Utc::now() + chrono::Duration::minutes(FLOW_MINUTES),
        poll_hash: token_hash(&poll),
        client,
    };
    (poll, flow.token())
}

/// Collect an allowed sign-in: who allowed it, and the app password made
/// for it. `None` until then (and after: it works once).
pub async fn collect_flow(st: &AppState, poll: &str) -> ApiResult<Option<(String, String)>> {
    let mut tx = st.db.begin().await?;
    // (Kept until it expires, so it can't be allowed a second time.)
    let row: Option<(i64, String, String)> = sqlx::query_as(
        "UPDATE login_flows f SET collected = TRUE FROM users u
         WHERE f.poll_hash = $1 AND u.id = f.user_id
           AND NOT f.collected AND f.expires_at > now()
         RETURNING u.id, u.username, f.client",
    )
    .bind(token_hash(poll))
    .fetch_optional(&mut *tx)
    .await?;
    let Some((user_id, username, client)) = row else {
        return Ok(None);
    };
    let password = random_token(36);
    sqlx::query("INSERT INTO app_passwords (user_id, name, token_hash) VALUES ($1, $2, $3)")
        .bind(user_id)
        .bind(client)
        .bind(token_hash(&password))
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(Some((username, password)))
}

/// The user signing in as `username` with an app password, and its id.
/// Nothing else is accepted here: not the account's own password.
pub async fn verify(
    st: &AppState,
    username: &str,
    password: &str,
) -> ApiResult<Option<(User, i64)>> {
    let row: Option<(i64, i64, String, bool, bool)> = sqlx::query_as(
        "SELECT p.id, u.id, u.username, u.is_admin,
                COALESCE(p.last_used_at < now() - interval '5 minutes', TRUE)
         FROM app_passwords p JOIN users u ON u.id = p.user_id
         WHERE p.token_hash = $1 AND u.username = $2",
    )
    .bind(token_hash(password))
    .bind(username)
    .fetch_optional(&st.db)
    .await?;
    let Some((pw_id, id, username, is_admin, stale)) = row else {
        return Ok(None);
    };
    if stale {
        sqlx::query("UPDATE app_passwords SET last_used_at = now() WHERE id = $1")
            .bind(pw_id)
            .execute(&st.db)
            .await?;
    }
    let user = User {
        id,
        username,
        is_admin,
    };
    Ok(Some((user, pw_id)))
}

/// Revoke one of the user's app passwords.
pub async fn revoke(st: &AppState, user_id: i64, id: i64) -> ApiResult<()> {
    let r = sqlx::query("DELETE FROM app_passwords WHERE id = $1 AND user_id = $2")
        .bind(id)
        .bind(user_id)
        .execute(&st.db)
        .await?;
    if r.rows_affected() == 0 {
        return Err(ApiError::NotFound);
    }
    Ok(())
}

/// `GET /api/app-passwords`
pub async fn list(
    State(st): State<AppState>,
    AuthUser(u): AuthUser,
) -> ApiResult<Json<Vec<AppPassword>>> {
    Ok(Json(
        sqlx::query_as(
            "SELECT id, name, created_at, last_used_at FROM app_passwords
             WHERE user_id = $1 ORDER BY id DESC",
        )
        .bind(u.id)
        .fetch_all(&st.db)
        .await?,
    ))
}

/// `DELETE /api/app-passwords/{id}`
pub async fn delete(
    State(st): State<AppState>,
    AuthUser(u): AuthUser,
    Path(id): Path<i64>,
) -> ApiResult<Json<serde_json::Value>> {
    revoke(&st, u.id, id).await?;
    Ok(Json(json!({})))
}

/// `GET /api/connect/{flow}`: which app is asking.
pub async fn flow_info(
    State(st): State<AppState>,
    AuthUser(_): AuthUser,
    Path(flow): Path<String>,
) -> ApiResult<Json<serde_json::Value>> {
    let flow = Flow::parse(&flow).ok_or(ApiError::NotFound)?;
    let allowed: bool =
        sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM login_flows WHERE poll_hash = $1)")
            .bind(&flow.poll_hash)
            .fetch_one(&st.db)
            .await?;
    if allowed {
        return Err(ApiError::NotFound);
    }
    Ok(Json(json!({ "client": flow.client })))
}

#[derive(Deserialize, utoipa::ToSchema)]
pub struct AllowReq {
    /// The user the page showed. (Another tab may have signed in as someone
    /// else since: their files are not what was agreed to.)
    pub user_id: i64,
}

/// `POST /api/connect/{flow}`: allow it to act as the signed-in user.
pub async fn flow_allow(
    State(st): State<AppState>,
    AuthUser(u): AuthUser,
    Path(flow): Path<String>,
    headers: HeaderMap,
    Json(req): Json<AllowReq>,
) -> ApiResult<Json<serde_json::Value>> {
    let flow = Flow::parse(&flow).ok_or(ApiError::NotFound)?;
    if req.user_id != u.id {
        return Err(conflict(
            "you are signed in as someone else now; reload the page",
        ));
    }
    let mut tx = st.db.begin().await?;
    // A password reset signs the user out everywhere: wait for one under
    // way, then see whether this session is still there.
    sqlx::query("SELECT 1 FROM users WHERE id = $1 FOR SHARE")
        .bind(u.id)
        .execute(&mut *tx)
        .await?;
    let signed_in: bool =
        sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM sessions WHERE token_hash = $1)")
            .bind(session_token(&headers).map(|t| token_hash(&t)))
            .fetch_one(&mut *tx)
            .await?;
    if !signed_in {
        return Err(ApiError::Unauthorized);
    }
    sqlx::query("DELETE FROM login_flows WHERE expires_at < now()")
        .execute(&mut *tx)
        .await?;
    let r = sqlx::query(
        "INSERT INTO login_flows (poll_hash, user_id, client, expires_at)
         VALUES ($1, $2, $3, $4) ON CONFLICT DO NOTHING",
    )
    .bind(&flow.poll_hash)
    .bind(u.id)
    .bind(&flow.client)
    .bind(flow.expires)
    .execute(&mut *tx)
    .await?;
    if r.rows_affected() == 0 {
        return Err(ApiError::NotFound);
    }
    tx.commit().await?;
    Ok(Json(json!({})))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn client_names() {
        assert_eq!(
            client_name("Mozilla/5.0 (iOS) Nextcloud-iOS/33.0.0"),
            "Nextcloud for iOS"
        );
        assert_eq!(
            client_name("Mozilla/5.0 (Android) Nextcloud-android/33.0.0"),
            "Nextcloud for Android"
        );
        assert_eq!(
            client_name("Mozilla/5.0 (Linux) mirall/4.0"),
            "Nextcloud for desktop"
        );
        assert_eq!(client_name("curl/8.1\u{7}"), "curl/8.1");
        assert_eq!(client_name(&"x".repeat(300)).len(), 80);
        assert_eq!(client_name("  "), "Unknown app");
    }
    #[test]
    fn page_tokens() {
        let flow = |mins| Flow {
            expires: Utc::now() + chrono::Duration::minutes(mins),
            poll_hash: token_hash("p"),
            client: "Zoë".into(),
        };
        let t = flow(1).token();
        let f = Flow::parse(&t).unwrap();
        assert_eq!((f.poll_hash, f.client), (token_hash("p"), "Zoë".into()));
        assert!(Flow::parse(&flow(-1).token()).is_none(), "expired");
        // Changed anywhere, cut short, or not ours at all.
        for i in 0..t.len() {
            let c = if &t[i..=i] == "0" { "1" } else { "0" };
            assert!(Flow::parse(&format!("{}{c}{}", &t[..i], &t[i + 1..])).is_none());
        }
        for bad in ["", "00", "zz", &t[..64], &t[..t.len() - 2]] {
            assert!(Flow::parse(bad).is_none(), "{bad}");
        }
    }
}
