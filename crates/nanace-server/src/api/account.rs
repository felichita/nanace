use actix_web::{HttpResponse, web};
use uuid::Uuid;

use crate::audit::{self, AuditEvent};
use crate::auth::AuthUser;
use crate::error::{ApiError, ApiResult};
use crate::{AppState, LOG_COMPONENT, db};

pub fn configure(cfg: &mut web::ServiceConfig) {
    cfg.route("/me", web::delete().to(delete_account));
}

/// Removes what lets a user act (memberships, tokens, login codes) and
/// anonymizes the row, which stays because pages and audit entries reference
/// it. The caller deletes the user's P2P peers with [`delete_peers`].
pub(crate) async fn erase_user(tx: &mut sqlx::Transaction<'static, sqlx::Postgres>, user_id: Uuid) -> ApiResult<()> {
    sqlx::query("DELETE FROM org_members WHERE user_id = $1")
        .bind(user_id)
        .execute(&mut **tx)
        .await?;
    sqlx::query("DELETE FROM api_tokens WHERE user_id = $1")
        .bind(user_id)
        .execute(&mut **tx)
        .await?;
    sqlx::query("DELETE FROM login_codes WHERE user_id = $1")
        .bind(user_id)
        .execute(&mut **tx)
        .await?;
    sqlx::query(
        "UPDATE users SET email = 'deleted-' || id || '@deleted.invalid', display_name = NULL, google_sub = NULL, \
                last_login_at = NULL, service_org_id = NULL, deleted_at = now() WHERE id = $1",
    )
    .bind(user_id)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// Deletes the P2P peers (and with them any presence left) of erased users.
/// Their rows stay, so nothing cascades from them. Call it last in the
/// transaction: from here on it runs under row-level security, as each of
/// those users in turn, because a peer is deleted only by its owner.
pub(crate) async fn delete_peers(
    tx: &mut sqlx::Transaction<'static, sqlx::Postgres>,
    user_ids: &[Uuid],
) -> ApiResult<()> {
    for user_id in user_ids {
        db::enter_user_scope(tx, *user_id).await?;
        sqlx::query("DELETE FROM p2p_peers WHERE user_id = $1")
            .bind(user_id)
            .execute(&mut **tx)
            .await?;
    }
    Ok(())
}

/// Deletes an organization with everything in it (teams, memberships,
/// contexts, links, trash, its audit history, its service accounts) inside
/// `tx`. The caller deletes the Qdrant collection after commit and passes the
/// returned service accounts to [`delete_peers`]. Contexts are removed by the
/// foreign-key cascade, which PostgreSQL runs without row security.
pub(crate) async fn delete_org(
    tx: &mut sqlx::Transaction<'static, sqlx::Postgres>,
    org_id: Uuid,
) -> ApiResult<Vec<Uuid>> {
    // A service account exists only for its organization and ends with it.
    let service_accounts: Vec<Uuid> = sqlx::query_scalar("SELECT id FROM users WHERE service_org_id = $1 FOR UPDATE")
        .bind(org_id)
        .fetch_all(&mut **tx)
        .await?;
    for account in &service_accounts {
        erase_user(tx, *account).await?;
    }
    sqlx::query("DELETE FROM audit_logs WHERE org_id = $1")
        .bind(org_id)
        .execute(&mut **tx)
        .await?;
    sqlx::query("DELETE FROM organizations WHERE id = $1")
        .bind(org_id)
        .execute(&mut **tx)
        .await?;
    Ok(service_accounts)
}

/// Erases the caller's account (GDPR): memberships, tokens and login codes go,
/// the user row is anonymized, and organizations where the caller is the only
/// member are deleted. Pages they wrote stay with their teams, attributed to a
/// deleted user. Refused while the caller is the last admin of an organization
/// that has other members. Needs an interactive session.
async fn delete_account(state: web::Data<AppState>, user: AuthUser) -> ApiResult<HttpResponse> {
    user.require_session()?;
    let mut tx = state.pool.begin().await?;
    sqlx::query("SELECT id FROM users WHERE id = $1 FOR UPDATE")
        .bind(user.user_id)
        .execute(&mut *tx)
        .await?;
    let orgs: Vec<(Uuid, String, String)> = sqlx::query_as(
        "SELECT o.id, o.name, m.role FROM org_members m JOIN organizations o ON o.id = m.org_id \
         WHERE m.user_id = $1 ORDER BY o.name",
    )
    .bind(user.user_id)
    .fetch_all(&mut *tx)
    .await?;

    let (mut sole, mut blocked) = (Vec::new(), Vec::new());
    for (org_id, name, role) in &orgs {
        // Locked like member removal, so admins cannot leave concurrently.
        // People only: service accounts cannot take the organization over,
        // so one that has nobody else left is deleted with them in it.
        let members: Vec<(Uuid, String)> = sqlx::query_as(
            "SELECT m.user_id, m.role FROM org_members m JOIN users u ON u.id = m.user_id \
             WHERE m.org_id = $1 AND u.service_org_id IS NULL FOR UPDATE OF m",
        )
        .bind(org_id)
        .fetch_all(&mut *tx)
        .await?;
        let admins = members.iter().filter(|(_, r)| r == "admin").count();
        if members.len() == 1 {
            sole.push(*org_id);
        } else if role == "admin" && admins == 1 {
            blocked.push(name.clone());
        }
    }
    if !blocked.is_empty() {
        return Err(ApiError::Conflict(format!(
            "make another member a workspace admin first: {}",
            blocked.join(", ")
        )));
    }

    // The caller's peers, and those of the service accounts that end with
    // an organization deleted here.
    let mut erased = vec![user.user_id];
    for org_id in &sole {
        erased.extend(delete_org(&mut tx, *org_id).await?);
    }
    erase_user(&mut tx, user.user_id).await?;
    audit::record(
        &mut *tx,
        AuditEvent {
            org_id: None,
            actor: user.user_id,
            action: "user.delete",
            resource_type: "user",
            resource_id: Some(user.user_id),
            details: serde_json::json!({ "deleted_orgs": sole }),
        },
    )
    .await?;
    delete_peers(&mut tx, &erased).await?;
    tx.commit().await?;

    for org_id in sole {
        if let Err(err) = state.vectors.delete_collection(org_id).await {
            tracing::warn!(
                event = "vector_collection_delete_failed",
                component = LOG_COMPONENT,
                org_id = %org_id,
                error = %format!("{err:#}"),
                "collection of a deleted organization was left behind"
            );
        }
    }
    Ok(HttpResponse::NoContent().finish())
}
