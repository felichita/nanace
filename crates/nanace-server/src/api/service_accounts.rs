//! Service accounts: users of one organization that agents and automation
//! act as. Nobody signs in as one. An org admin, in an interactive session,
//! creates the account and issues its access tokens; team admins then give
//! it a team role like any other member.

use actix_web::{HttpResponse, web};
use chrono::{DateTime, Utc};
use nanace_core::validate;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::api::{account, tokens};
use crate::audit::{self, AuditEvent};
use crate::auth::{AuthUser, TokenScope};
use crate::error::{ApiError, ApiResult};
use crate::{AppState, access};

pub fn configure(cfg: &mut web::ServiceConfig) {
    cfg.route("/orgs/{org_id}/service-accounts", web::post().to(create))
        .route("/orgs/{org_id}/service-accounts", web::get().to(list))
        .route("/orgs/{org_id}/service-accounts/{user_id}", web::delete().to(delete))
        .route(
            "/orgs/{org_id}/service-accounts/{user_id}/tokens",
            web::post().to(create_token),
        )
        .route(
            "/orgs/{org_id}/service-accounts/{user_id}/tokens",
            web::get().to(list_tokens),
        )
        .route(
            "/orgs/{org_id}/service-accounts/{user_id}/tokens/{token_id}",
            web::delete().to(revoke_token),
        );
}

/// Every service account's email ends with this. `.invalid` is reserved
/// (RFC 2606): no mailbox and no identity provider can have such an address,
/// so a person can never sign in as a service account by owning its email.
pub(crate) const EMAIL_SUFFIX: &str = ".service.invalid";

const MAX_PER_ORG: i64 = 100;

/// Whether an email is in the namespace of service accounts.
pub(crate) fn is_service_email(email: &str) -> bool {
    email.ends_with(EMAIL_SUFFIX)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CreateRequest {
    /// Local part of the account's email; unique in the organization.
    name: String,
    display_name: Option<String>,
}

#[derive(Serialize, sqlx::FromRow)]
struct AccountRow {
    user_id: Uuid,
    email: String,
    display_name: Option<String>,
    created_at: DateTime<Utc>,
    /// Tokens that work now.
    active_tokens: i64,
}

/// Creating accounts and issuing or revoking their tokens needs an
/// interactive session of an org admin, like a person's own tokens do: a
/// leaked access token of an admin cannot mint credentials.
async fn require_admin_session(state: &AppState, org_id: Uuid, user: &AuthUser) -> ApiResult<()> {
    user.require_session()?;
    access::require_org_admin(&state.pool, org_id, user.user_id).await
}

/// The account must be a service account of this organization. Anything
/// else, a person's id included, is `404`.
async fn require_account(
    executor: impl sqlx::PgExecutor<'_>,
    org_id: Uuid,
    user_id: Uuid,
    lock: bool,
) -> ApiResult<()> {
    let sql = if lock {
        "SELECT id FROM users WHERE id = $1 AND service_org_id = $2 AND deleted_at IS NULL FOR UPDATE"
    } else {
        "SELECT id FROM users WHERE id = $1 AND service_org_id = $2 AND deleted_at IS NULL"
    };
    let found: Option<Uuid> = sqlx::query_scalar(sql)
        .bind(user_id)
        .bind(org_id)
        .fetch_optional(executor)
        .await?;
    found.map(|_| ()).ok_or(ApiError::NotFound)
}

async fn create(
    state: web::Data<AppState>,
    user: AuthUser,
    path: web::Path<Uuid>,
    body: web::Json<CreateRequest>,
) -> ApiResult<HttpResponse> {
    let org_id = path.into_inner();
    require_admin_session(&state, org_id, &user).await?;
    validate::slug("name", &body.name)?;
    let display_name = body
        .display_name
        .as_deref()
        .map(|n| validate::display_name("display_name", n))
        .transpose()?;

    let mut tx = state.pool.begin().await?;
    // Locks the org so that concurrent creations are counted one by one.
    let slug: Option<String> = sqlx::query_scalar("SELECT slug FROM organizations WHERE id = $1 FOR UPDATE")
        .bind(org_id)
        .fetch_optional(&mut *tx)
        .await?;
    let slug = slug.ok_or(ApiError::NotFound)?;
    let existing: i64 =
        sqlx::query_scalar("SELECT count(*) FROM users WHERE service_org_id = $1 AND deleted_at IS NULL")
            .bind(org_id)
            .fetch_one(&mut *tx)
            .await?;
    if existing >= MAX_PER_ORG {
        return Err(ApiError::Conflict(
            "too many service accounts; delete one first".to_owned(),
        ));
    }
    // The org slug is unique and never changes, so the address is unique to
    // this organization.
    let email = validate::email(&format!("{}@{slug}{EMAIL_SUFFIX}", body.name))?;
    let user_id = Uuid::new_v4();
    let created_at: DateTime<Utc> = sqlx::query_scalar(
        "INSERT INTO users (id, email, display_name, service_org_id) VALUES ($1, $2, $3, $4) RETURNING created_at",
    )
    .bind(user_id)
    .bind(&email)
    .bind(&display_name)
    .bind(org_id)
    .fetch_one(&mut *tx)
    .await?;
    sqlx::query("INSERT INTO org_members (org_id, user_id, role) VALUES ($1, $2, 'member')")
        .bind(org_id)
        .bind(user_id)
        .execute(&mut *tx)
        .await?;
    audit::record(
        &mut *tx,
        AuditEvent {
            org_id: Some(org_id),
            actor: user.user_id,
            action: "service_account.create",
            resource_type: "user",
            resource_id: Some(user_id),
            details: serde_json::json!({ "email": email }),
        },
    )
    .await?;
    tx.commit().await?;
    Ok(HttpResponse::Created().json(AccountRow {
        user_id,
        email,
        display_name,
        created_at,
        active_tokens: 0,
    }))
}

async fn list(state: web::Data<AppState>, user: AuthUser, path: web::Path<Uuid>) -> ApiResult<HttpResponse> {
    let org_id = path.into_inner();
    access::require_org_admin(&state.pool, org_id, user.user_id).await?;
    let accounts: Vec<AccountRow> = sqlx::query_as(
        "SELECT u.id AS user_id, u.email, u.display_name, u.created_at, \
                (SELECT count(*) FROM api_tokens t \
                 WHERE t.user_id = u.id AND t.revoked_at IS NULL AND t.expires_at > now()) AS active_tokens \
         FROM users u WHERE u.service_org_id = $1 AND u.deleted_at IS NULL ORDER BY u.email",
    )
    .bind(org_id)
    .fetch_all(&state.pool)
    .await?;
    Ok(HttpResponse::Ok().json(accounts))
}

/// Deletes the account: its tokens stop working at once, its memberships
/// and P2P peers go. Pages it wrote stay with their teams, attributed to a
/// deleted user, as for a person's account.
async fn delete(state: web::Data<AppState>, user: AuthUser, path: web::Path<(Uuid, Uuid)>) -> ApiResult<HttpResponse> {
    let (org_id, account_id) = path.into_inner();
    require_admin_session(&state, org_id, &user).await?;

    let mut tx = state.pool.begin().await?;
    require_account(&mut *tx, org_id, account_id, true).await?;
    account::erase_user(&mut tx, account_id).await?;
    audit::record(
        &mut *tx,
        AuditEvent {
            org_id: Some(org_id),
            actor: user.user_id,
            action: "service_account.delete",
            resource_type: "user",
            resource_id: Some(account_id),
            details: serde_json::json!({}),
        },
    )
    .await?;
    // Last in the transaction: from here on it runs under row-level security.
    account::delete_peers(&mut tx, &[account_id]).await?;
    tx.commit().await?;
    Ok(HttpResponse::NoContent().finish())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CreateTokenRequest {
    name: String,
    scope: TokenScope,
    expires_in_days: Option<i32>,
}

/// Issues a token of the service account. Shown once, to the admin; the
/// token then rotates itself like any other (`/me/tokens/current/rotate`).
async fn create_token(
    state: web::Data<AppState>,
    user: AuthUser,
    path: web::Path<(Uuid, Uuid)>,
    body: web::Json<CreateTokenRequest>,
) -> ApiResult<HttpResponse> {
    let (org_id, account_id) = path.into_inner();
    require_admin_session(&state, org_id, &user).await?;
    let name = validate::display_name("name", &body.name)?;
    let days = tokens::expiry_days(body.expires_in_days)?;

    let mut tx = state.pool.begin().await?;
    require_account(&mut *tx, org_id, account_id, true).await?;
    let created = tokens::issue(&mut tx, account_id, &name, body.scope, days).await?;
    audit::record(
        &mut *tx,
        AuditEvent {
            org_id: Some(org_id),
            actor: user.user_id,
            action: "service_account.token.create",
            resource_type: "api_token",
            resource_id: Some(created.row.id),
            details: serde_json::json!({ "user_id": account_id, "scope": body.scope, "expires_in_days": days }),
        },
    )
    .await?;
    tx.commit().await?;
    Ok(HttpResponse::Created().json(created))
}

async fn list_tokens(
    state: web::Data<AppState>,
    user: AuthUser,
    path: web::Path<(Uuid, Uuid)>,
) -> ApiResult<HttpResponse> {
    let (org_id, account_id) = path.into_inner();
    access::require_org_admin(&state.pool, org_id, user.user_id).await?;
    require_account(&state.pool, org_id, account_id, false).await?;
    Ok(HttpResponse::Ok().json(tokens::list_of(&state.pool, account_id).await?))
}

async fn revoke_token(
    state: web::Data<AppState>,
    user: AuthUser,
    path: web::Path<(Uuid, Uuid, Uuid)>,
) -> ApiResult<HttpResponse> {
    let (org_id, account_id, token_id) = path.into_inner();
    require_admin_session(&state, org_id, &user).await?;
    require_account(&state.pool, org_id, account_id, false).await?;
    tokens::revoke(
        &state,
        tokens::Revocation {
            owner: account_id,
            actor: user.user_id,
            service_org: Some(org_id),
        },
        token_id,
    )
    .await
}
