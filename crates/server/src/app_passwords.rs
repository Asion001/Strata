//! App passwords (one per connected app, revocable on its own) and the
//! sign-in an app starts and the user allows in the browser.
//!
//! The app gets a poll token and a page to open. Knowing the page's token
//! only lets a signed-in user allow the app; only the poll token collects
//! the password, once.

use axum::Json;
use axum::extract::{Path, State};
use chrono::{DateTime, Utc};
use serde::Serialize;
use serde_json::json;

use crate::auth::{AuthUser, User, random_token, token_hash};
use crate::error::{ApiError, ApiResult};
use crate::state::AppState;

/// How long a started sign-in may take.
const FLOW_MINUTES: i32 = 20;
/// Sign-ins waiting at once. Anyone can start one, so past this the oldest
/// go, allowed ones last (starting one is never refused).
const FLOWS_MAX: i64 = 10_000;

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

/// Start a sign-in for `client`: (poll token, page token).
pub async fn start_flow(st: &AppState, client: &str) -> ApiResult<(String, String)> {
    let (poll, flow) = (random_token(48), random_token(48));
    sqlx::query(
        "DELETE FROM login_flows WHERE created_at < now() - make_interval(mins => $1)
            OR poll_hash IN (SELECT poll_hash FROM login_flows 
                ORDER BY (user_id IS NOT NULL) DESC, created_at DESC OFFSET $2)",
    )
    .bind(FLOW_MINUTES)
    .bind(FLOWS_MAX - 1)
    .execute(&st.db)
    .await?;
    sqlx::query("INSERT INTO login_flows (poll_hash, flow_hash, client) VALUES ($1, $2, $3)")
        .bind(token_hash(&poll))
        .bind(token_hash(&flow))
        .bind(client)
        .execute(&st.db)
        .await?;
    Ok((poll, flow))
}

/// Collect an allowed sign-in: who allowed it, and the app password made
/// for it. `None` until then (and after: it works once).
pub async fn collect_flow(st: &AppState, poll: &str) -> ApiResult<Option<(String, String)>> {
    let mut tx = st.db.begin().await?;
    let row: Option<(i64, String, String)> = sqlx::query_as(
        "DELETE FROM login_flows f USING users u
         WHERE f.poll_hash = $1 AND u.id = f.user_id
           AND f.created_at > now() - make_interval(mins => $2)
         RETURNING u.id, u.username, f.client",
    )
    .bind(token_hash(poll))
    .bind(FLOW_MINUTES)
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
    let client: Option<String> = sqlx::query_scalar(
        "SELECT client FROM login_flows
         WHERE flow_hash = $1 AND user_id IS NULL
           AND created_at > now() - make_interval(mins => $2)",
    )
    .bind(token_hash(&flow))
    .bind(FLOW_MINUTES)
    .fetch_optional(&st.db)
    .await?;
    let client = client.ok_or(ApiError::NotFound)?;
    Ok(Json(json!({ "client": client })))
}

/// `POST /api/connect/{flow}`: allow it to act as the signed-in user.
pub async fn flow_allow(
    State(st): State<AppState>,
    AuthUser(u): AuthUser,
    Path(flow): Path<String>,
) -> ApiResult<Json<serde_json::Value>> {
    let r = sqlx::query(
        "UPDATE login_flows SET user_id = $2
         WHERE flow_hash = $1 AND user_id IS NULL
           AND created_at > now() - make_interval(mins => $3)",
    )
    .bind(token_hash(&flow))
    .bind(u.id)
    .bind(FLOW_MINUTES)
    .execute(&st.db)
    .await?;
    if r.rows_affected() == 0 {
        return Err(ApiError::NotFound);
    }
    Ok(Json(json!({})))
}

#[cfg(test)]
mod tests {
    use super::client_name;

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
}
