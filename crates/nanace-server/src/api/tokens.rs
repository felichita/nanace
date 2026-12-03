use actix_web::{HttpResponse, web};
use chrono::{DateTime, Utc};
use nanace_core::validate;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::audit::{self, AuditEvent};
use crate::auth::{AnyScopeUser, AuthMethod, AuthUser, PAT_PREFIX, TokenScope};
use crate::error::{ApiError, ApiResult};
use crate::secret::{random_token, sha256_hex};
use crate::{AppState, db};

pub fn configure(cfg: &mut web::ServiceConfig) {
    cfg.route("/me/tokens", web::post().to(create_token))
        .route("/me/tokens", web::get().to(list_tokens))
        // Before `{token_id}`, which would otherwise match "current".
        .route("/me/tokens/current", web::delete().to(revoke_current_token))
        .route("/me/tokens/current/rotate", web::post().to(rotate_current_token))
        .route("/me/tokens/{token_id}", web::delete().to(revoke_token));
}

const DEFAULT_EXPIRY_DAYS: i32 = 90;
const MAX_EXPIRY_DAYS: i32 = 365;
const MAX_ACTIVE_TOKENS: i64 = 50;
/// `nnc_pat_` plus four secret characters: enough to tell tokens apart.
const DISPLAY_PREFIX_LEN: usize = PAT_PREFIX.len() + 4;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CreateTokenRequest {
    name: String,
    scope: TokenScope,
    expires_in_days: Option<i32>,
}

#[derive(Serialize, sqlx::FromRow)]
pub(crate) struct TokenRow {
    pub(crate) id: Uuid,
    name: String,
    token_prefix: String,
    scope: String,
    created_at: DateTime<Utc>,
    expires_at: DateTime<Utc>,
    last_used_at: Option<DateTime<Utc>>,
    revoked_at: Option<DateTime<Utc>>,
    /// Set when the token was replaced by rotation; it stops working soon after.
    rotated_at: Option<DateTime<Utc>>,
}

#[derive(Serialize)]
pub(crate) struct CreatedToken {
    #[serde(flatten)]
    pub(crate) row: TokenRow,
    /// Shown once; only its hash is stored.
    token: String,
}

/// The lifetime a new token gets: the requested one, or the default.
pub(crate) fn expiry_days(requested: Option<i32>) -> ApiResult<i32> {
    let days = requested.unwrap_or(DEFAULT_EXPIRY_DAYS);
    if !(1..=MAX_EXPIRY_DAYS).contains(&days) {
        return Err(ApiError::BadRequest("expires_in_days must be 1-365".to_owned()));
    }
    Ok(days)
}

/// Inserts a new token of `owner`, the first of its rotation chain. The
/// caller has decided that the token may exist and records the audit entry.
pub(crate) async fn issue(
    tx: &mut sqlx::Transaction<'static, sqlx::Postgres>,
    owner: Uuid,
    name: &str,
    scope: TokenScope,
    days: i32,
) -> ApiResult<CreatedToken> {
    let token = format!("{PAT_PREFIX}{}", random_token(32)?);
    // Serializes concurrent creations for the same user for the count check.
    sqlx::query("SELECT id FROM users WHERE id = $1 FOR UPDATE")
        .bind(owner)
        .execute(&mut **tx)
        .await?;
    let active: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM api_tokens WHERE user_id = $1 AND revoked_at IS NULL AND expires_at > now()",
    )
    .bind(owner)
    .fetch_one(&mut **tx)
    .await?;
    if active >= MAX_ACTIVE_TOKENS {
        return Err(ApiError::Conflict(
            "too many active tokens; revoke one first".to_owned(),
        ));
    }
    let row: TokenRow = sqlx::query_as(
        "INSERT INTO api_tokens (id, user_id, name, token_hash, token_prefix, scope, expires_at, chain_id) \
         VALUES ($1, $2, $3, $4, $5, $6, now() + make_interval(days => $7), $1) \
         RETURNING id, name, token_prefix, scope, created_at, expires_at, last_used_at, revoked_at, rotated_at",
    )
    .bind(Uuid::new_v4())
    .bind(owner)
    .bind(name)
    .bind(sha256_hex(&token))
    .bind(&token[..DISPLAY_PREFIX_LEN])
    .bind(scope.as_str())
    .bind(days)
    .fetch_one(&mut **tx)
    .await?;
    Ok(CreatedToken { row, token })
}

async fn create_token(
    state: web::Data<AppState>,
    user: AuthUser,
    body: web::Json<CreateTokenRequest>,
) -> ApiResult<HttpResponse> {
    user.require_session()?;
    let name = validate::display_name("name", &body.name)?;
    let days = expiry_days(body.expires_in_days)?;

    let mut tx = state.pool.begin().await?;
    let created = issue(&mut tx, user.user_id, &name, body.scope, days).await?;
    audit::record(
        &mut *tx,
        AuditEvent {
            org_id: None,
            actor: user.user_id,
            action: "token.create",
            resource_type: "api_token",
            resource_id: Some(created.row.id),
            details: serde_json::json!({ "scope": body.scope, "expires_in_days": days }),
        },
    )
    .await?;
    tx.commit().await?;
    Ok(HttpResponse::Created().json(created))
}

/// Every token of `owner`, newest first; never the secrets.
pub(crate) async fn list_of(pool: &sqlx::PgPool, owner: Uuid) -> ApiResult<Vec<TokenRow>> {
    Ok(sqlx::query_as(
        "SELECT id, name, token_prefix, scope, created_at, expires_at, last_used_at, revoked_at, rotated_at \
         FROM api_tokens WHERE user_id = $1 ORDER BY created_at DESC",
    )
    .bind(owner)
    .fetch_all(pool)
    .await?)
}

async fn list_tokens(state: web::Data<AppState>, user: AuthUser) -> ApiResult<HttpResponse> {
    Ok(HttpResponse::Ok().json(list_of(&state.pool, user.user_id).await?))
}

async fn revoke_token(state: web::Data<AppState>, user: AuthUser, path: web::Path<Uuid>) -> ApiResult<HttpResponse> {
    user.require_session()?;
    revoke(&state, Revocation::own(user.user_id), path.into_inner()).await
}

/// Revokes the token that authenticates this request (sign-out for clients
/// such as the desktop app). Any scope may revoke itself.
async fn revoke_current_token(state: web::Data<AppState>, user: AnyScopeUser) -> ApiResult<HttpResponse> {
    let AuthMethod::Token { id, .. } = user.method else {
        return Err(ApiError::BadRequest(
            "request is not authenticated with a token".to_owned(),
        ));
    };
    revoke(&state, Revocation::own(user.user_id), id).await
}

/// How long a rotated token keeps working, so clients that already loaded it
/// (for example a running Claude session) are not cut off mid-task.
const ROTATION_GRACE_HOURS: i32 = 24;

/// Replaces the token that authenticates this request with a new one of the
/// same name, scope and lifetime. Lets clients rotate credentials without an
/// interactive session; the rotation chain still ends one year after the
/// first token was issued, and a token can be rotated only once.
async fn rotate_current_token(state: web::Data<AppState>, user: AnyScopeUser) -> ApiResult<HttpResponse> {
    let AuthMethod::Token { id, .. } = user.method else {
        return Err(ApiError::BadRequest(
            "request is not authenticated with a token".to_owned(),
        ));
    };
    let token = format!("{PAT_PREFIX}{}", random_token(32)?);

    let mut tx = state.pool.begin().await?;
    let rotated: Option<Option<chrono::DateTime<Utc>>> = sqlx::query_scalar(
        "SELECT rotated_at FROM api_tokens \
         WHERE id = $1 AND user_id = $2 AND revoked_at IS NULL AND expires_at > now() FOR UPDATE",
    )
    .bind(id)
    .bind(user.user_id)
    .fetch_optional(&mut *tx)
    .await?;
    match rotated {
        None => return Err(ApiError::Unauthorized),
        Some(Some(_)) => return Err(ApiError::Conflict("token was already rotated".to_owned())),
        Some(None) => {}
    }
    // Same lifetime as the old token, capped at one year after the chain began.
    let row: Option<TokenRow> = sqlx::query_as(
        "INSERT INTO api_tokens (id, user_id, name, token_hash, token_prefix, scope, expires_at, chain_started_at, \
                                 chain_id) \
         SELECT $1, user_id, name, $2, $3, scope, \
                LEAST(now() + (expires_at - created_at), chain_started_at + interval '365 days'), chain_started_at, \
                chain_id \
         FROM api_tokens \
         WHERE id = $4 AND chain_started_at + interval '365 days' > now() + interval '1 day' \
         RETURNING id, name, token_prefix, scope, created_at, expires_at, last_used_at, revoked_at, rotated_at",
    )
    .bind(Uuid::new_v4())
    .bind(sha256_hex(&token))
    .bind(&token[..DISPLAY_PREFIX_LEN])
    .bind(id)
    .fetch_optional(&mut *tx)
    .await?;
    let row = row.ok_or_else(|| {
        ApiError::Conflict("token is at its maximum age; sign in again to issue a new one".to_owned())
    })?;
    sqlx::query(
        "UPDATE api_tokens SET rotated_at = now(), \
                expires_at = LEAST(expires_at, now() + make_interval(hours => $2)) WHERE id = $1",
    )
    .bind(id)
    .bind(ROTATION_GRACE_HOURS)
    .execute(&mut *tx)
    .await?;
    audit::record(
        &mut *tx,
        AuditEvent {
            org_id: None,
            actor: user.user_id,
            action: "token.rotate",
            resource_type: "api_token",
            resource_id: Some(row.id),
            details: serde_json::json!({ "previous_id": id }),
        },
    )
    .await?;
    tx.commit().await?;
    Ok(HttpResponse::Created().json(CreatedToken { row, token }))
}

/// Whose token is revoked, and who does it.
pub(crate) struct Revocation {
    /// The user the token belongs to.
    pub(crate) owner: Uuid,
    pub(crate) actor: Uuid,
    /// Set when an org admin revokes a token of the org's service account.
    pub(crate) service_org: Option<Uuid>,
}

impl Revocation {
    fn own(user_id: Uuid) -> Self {
        Self {
            owner: user_id,
            actor: user_id,
            service_org: None,
        }
    }
}

/// Revokes the token and every other token of its rotation chain.
pub(crate) async fn revoke(state: &AppState, who: Revocation, token_id: Uuid) -> ApiResult<HttpResponse> {
    let mut tx = state.pool.begin().await?;
    let chains: Vec<Uuid> = sqlx::query_scalar(
        "UPDATE api_tokens SET revoked_at = now() \
         WHERE user_id = $2 AND revoked_at IS NULL AND chain_id = \
               (SELECT chain_id FROM api_tokens WHERE id = $1 AND user_id = $2 AND revoked_at IS NULL) \
         RETURNING chain_id",
    )
    .bind(token_id)
    .bind(who.owner)
    .fetch_all(&mut *tx)
    .await?;
    let Some(chain_id) = chains.first().copied() else {
        return Err(ApiError::NotFound);
    };
    let revoked = chains.len();
    audit::record(
        &mut *tx,
        AuditEvent {
            org_id: who.service_org,
            actor: who.actor,
            action: if who.service_org.is_some() {
                "service_account.token.revoke"
            } else {
                "token.revoke"
            },
            resource_type: "api_token",
            resource_id: Some(token_id),
            details: match who.service_org {
                Some(_) => serde_json::json!({ "revoked_in_chain": revoked, "user_id": who.owner }),
                None => serde_json::json!({ "revoked_in_chain": revoked }),
            },
        },
    )
    .await?;
    // A P2P peer announced with this token stops being present with it. Last
    // in the transaction: from here on it runs under row-level security, as
    // the token's owner (presence is the owner's, whoever revokes).
    db::enter_user_scope(&mut tx, who.owner).await?;
    sqlx::query("DELETE FROM p2p_presence WHERE user_id = $1 AND auth_chain_id = $2")
        .bind(who.owner)
        .bind(chain_id)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(HttpResponse::NoContent().finish())
}
