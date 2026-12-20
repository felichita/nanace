use std::collections::HashMap;

use actix_web::{HttpResponse, web};
use chrono::{DateTime, Utc};
use nanace_core::policy::is_policy_page_title;
use nanace_core::{TeamRole, embedding_input_hash, validate, wiki_links};
use serde::{Deserialize, Serialize};
use sqlx::{Postgres, Transaction};
use uuid::Uuid;

use super::p2p::{PolicyChange, check_policy_page, sync_policy};
use crate::audit::{self, AuditEvent};
use crate::auth::{AuthUser, WriteUser};
use crate::error::{ApiError, ApiResult};
use crate::vectors::{self, Chunk};
use crate::{AppState, LOG_COMPONENT, access, db};

pub fn configure(cfg: &mut web::ServiceConfig) {
    cfg.route(
        "/orgs/{org_id}/teams/{team_id}/contexts",
        web::post().to(create_context),
    )
    .route("/orgs/{org_id}/teams/{team_id}/contexts", web::get().to(list_contexts))
    .route("/orgs/{org_id}/contexts/{context_id}", web::get().to(get_context))
    .route("/orgs/{org_id}/contexts/{context_id}", web::put().to(update_context))
    .route("/orgs/{org_id}/contexts/{context_id}", web::delete().to(delete_context))
    .route(
        "/orgs/{org_id}/contexts/{context_id}/links",
        web::get().to(context_links),
    );
}

/// Semantic neighbors shown as related contexts.
const RELATED_LIMIT: u64 = 5;
/// Minimum cosine similarity for a related context. bge-small scores
/// unrelated English text around 0.5-0.62, so lower values are mostly noise.
pub(crate) const DEFAULT_MIN_SCORE: f32 = 0.65;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ContextInput {
    title: String,
    content: String,
    #[serde(default)]
    tags: Vec<String>,
    /// Update only: the `updated_at` the edit was based on. A mismatch means
    /// someone else changed the context, and the update is rejected with 409.
    base_updated_at: Option<DateTime<Utc>>,
}

struct ValidContext {
    title: String,
    content: String,
    tags: Vec<String>,
    base_updated_at: Option<DateTime<Utc>>,
}

impl ContextInput {
    fn validate(self) -> ApiResult<ValidContext> {
        validate::content(&self.content)?;
        Ok(ValidContext {
            title: validate::title(&self.title)?,
            tags: validate::tags(&self.tags)?,
            content: self.content,
            base_updated_at: self.base_updated_at,
        })
    }
}

#[derive(Serialize, sqlx::FromRow)]
pub(crate) struct ContextRow {
    id: Uuid,
    org_id: Uuid,
    team_id: Uuid,
    title: String,
    content: String,
    tags: Vec<String>,
    created_by: Uuid,
    updated_by: Uuid,
    created_at: DateTime<Utc>,
    updated_at: DateTime<Utc>,
}

#[derive(Serialize, sqlx::FromRow)]
struct ContextSummary {
    id: Uuid,
    team_id: Uuid,
    title: String,
    tags: Vec<String>,
    updated_by: Uuid,
    updated_at: DateTime<Utc>,
}

/// [`vectors::embed_context`] with API errors.
pub(crate) async fn embed_context(state: &AppState, title: &str, content: &str) -> ApiResult<Vec<Chunk>> {
    vectors::embed_context(state.embedder.as_ref(), title, content)
        .await
        .map_err(embedding_unavailable)
}

fn embedding_unavailable(err: nanace_embed::EmbedError) -> ApiError {
    tracing::error!(event = "embedding_failed", component = LOG_COMPONENT, error = %err, "embedding failed");
    ApiError::Unavailable("embedding service")
}

/// Team, title and author of a context the caller can read; `NotFound`
/// otherwise.
async fn readable_context(
    tx: &mut Transaction<'static, Postgres>,
    context_id: Uuid,
) -> ApiResult<(Uuid, String, Uuid)> {
    let row: Option<(Uuid, String, Uuid)> =
        sqlx::query_as("SELECT team_id, title, created_by FROM contexts WHERE id = $1")
            .bind(context_id)
            .fetch_optional(&mut **tx)
            .await?;
    row.ok_or(ApiError::NotFound)
}

/// A write to a page, as far as its title matters.
pub(crate) struct TitleWrite<'a> {
    pub org_id: Uuid,
    pub team_id: Uuid,
    pub user_id: Uuid,
    pub role: TeamRole,
    /// `None` when the page is being created.
    pub context_id: Option<Uuid>,
    pub operation: &'static str,
    /// The page's title before the write, if it exists.
    pub current: Option<&'a str>,
    /// The title the write gives the page, if it sets one.
    pub new: Option<&'a str>,
    /// Who created the page, if it exists.
    pub created_by: Option<Uuid>,
}

/// Page-level write rules on top of the team role. `Policy:` and `Wiki:`
/// pages are written only by an admin of their team, and a team `agent` edits
/// only the pages it created: refuses the write otherwise, and audits the
/// refusal. Row-level security
/// enforces the same rule again for protected titles. A new title that only
/// looks protected (letters of another script) is refused here as well, so a
/// writer cannot plant a page that reads like the team's policy.
pub(crate) async fn require_title_access(state: &AppState, write: TitleWrite<'_>) -> ApiResult<()> {
    // The look-alike check applies to a title being given, not to one a page
    // already has: an existing page stays editable under its own title.
    let protected = write.current.is_some_and(validate::is_protected_title)
        || write.new.is_some_and(|new| {
            validate::is_protected_title(new)
                || (write.current != Some(new) && validate::resembles_protected_title(new))
        });
    // A team `agent` edits only the pages it created.
    let not_author = write.role == TeamRole::Agent && write.created_by.is_some_and(|author| author != write.user_id);
    // The protected rule is reported first: it holds whoever wrote the page.
    let protected_denied = protected && write.role != TeamRole::Admin;
    if !not_author && !protected_denied {
        return Ok(());
    }
    let not_author = !protected_denied;
    // Its own statement: the refused write is rolled back or never starts.
    audit::record(
        &state.pool,
        AuditEvent {
            org_id: Some(write.org_id),
            actor: write.user_id,
            action: if not_author {
                "context.agent_denied"
            } else {
                "context.protected_denied"
            },
            resource_type: "context",
            resource_id: write.context_id,
            details: serde_json::json!({ "team_id": write.team_id, "operation": write.operation }),
        },
    )
    .await?;
    Err(if not_author {
        ApiError::NotAuthor
    } else {
        ApiError::ProtectedPage
    })
}

/// Replaces the context's stored wiki links with those in `content`.
pub(crate) async fn replace_links(
    tx: &mut Transaction<'static, Postgres>,
    org_id: Uuid,
    context_id: Uuid,
    content: &str,
) -> ApiResult<()> {
    sqlx::query("DELETE FROM context_links WHERE source_id = $1")
        .bind(context_id)
        .execute(&mut **tx)
        .await?;
    let targets = wiki_links(content);
    if !targets.is_empty() {
        sqlx::query(
            "INSERT INTO context_links (org_id, source_id, target_key) \
             SELECT $1, $2, lower(t) FROM unnest($3::text[]) AS t ON CONFLICT DO NOTHING",
        )
        .bind(org_id)
        .bind(context_id)
        .bind(&targets)
        .execute(&mut **tx)
        .await?;
    }
    Ok(())
}

pub(crate) fn vector_store_unavailable(err: anyhow::Error) -> ApiError {
    tracing::error!(event = "vector_write_failed", component = LOG_COMPONENT, error = %format!("{err:#}"), "vector store write failed");
    ApiError::Unavailable("vector store")
}

async fn create_context(
    state: web::Data<AppState>,
    user: WriteUser,
    path: web::Path<(Uuid, Uuid)>,
    body: web::Json<ContextInput>,
) -> ApiResult<HttpResponse> {
    let (org_id, team_id) = path.into_inner();
    let role = access::require_team_role(&state.pool, org_id, team_id, user.user_id, TeamRole::Agent).await?;
    let input = body.into_inner().validate()?;
    require_title_access(
        &state,
        TitleWrite {
            org_id,
            team_id,
            user_id: user.user_id,
            role,
            context_id: None,
            operation: "create",
            current: None,
            new: Some(&input.title),
            created_by: None,
        },
    )
    .await?;
    check_policy_page(&input.title, &input.content)?;
    let context_id = Uuid::new_v4();

    let chunks = embed_context(&state, &input.title, &input.content).await?;
    let chunk_count = i32::try_from(chunks.len()).map_err(anyhow::Error::from)?;
    let hash = embedding_input_hash(&input.title, &input.content, state.embedder.model_id());

    let mut tx = db::scoped_tx(&state.pool, org_id, user.user_id).await?;
    let row: ContextRow = sqlx::query_as(
        "INSERT INTO contexts (id, org_id, team_id, title, content, tags, embedding_hash, embedding_model, \
                               chunk_count, created_by, updated_by) \
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $10) \
         RETURNING id, org_id, team_id, title, content, tags, created_by, updated_by, created_at, updated_at",
    )
    .bind(context_id)
    .bind(org_id)
    .bind(team_id)
    .bind(&input.title)
    .bind(&input.content)
    .bind(&input.tags)
    .bind(&hash)
    .bind(state.embedder.model_id())
    .bind(chunk_count)
    .bind(user.user_id)
    .fetch_one(&mut *tx)
    .await?;
    replace_links(&mut tx, org_id, context_id, &input.content).await?;
    if is_policy_page_title(&input.title) {
        let saved = PolicyChange::Saved(&input.content);
        sync_policy(&mut tx, org_id, team_id, user.user_id, context_id, saved).await?;
    }
    audit::record(
        &mut *tx,
        AuditEvent {
            org_id: Some(org_id),
            actor: user.user_id,
            action: "context.create",
            resource_type: "context",
            resource_id: Some(context_id),
            details: serde_json::json!({ "team_id": team_id, "chunks": chunk_count }),
        },
    )
    .await?;
    // Vectors are written before commit: if this fails nothing is committed.
    // If the commit fails afterwards the orphan points are harmless because
    // search results are re-checked against PostgreSQL.
    state
        .vectors
        .replace_context(org_id, team_id, context_id, chunks)
        .await
        .map_err(vector_store_unavailable)?;
    tx.commit().await?;

    Ok(HttpResponse::Created().json(row))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ListQuery {
    limit: Option<i64>,
    offset: Option<i64>,
    /// Only pages carrying this tag (compared after the usual tag
    /// normalization, so case does not matter).
    tag: Option<String>,
}

async fn list_contexts(
    state: web::Data<AppState>,
    user: AuthUser,
    path: web::Path<(Uuid, Uuid)>,
    query: web::Query<ListQuery>,
) -> ApiResult<HttpResponse> {
    let (org_id, team_id) = path.into_inner();
    access::require_team_role(&state.pool, org_id, team_id, user.user_id, TeamRole::Reader).await?;
    let limit = query.limit.unwrap_or(50);
    let offset = query.offset.unwrap_or(0);
    if !(1..=200).contains(&limit) || offset < 0 {
        return Err(ApiError::BadRequest(
            "limit must be 1-200 and offset non-negative".to_owned(),
        ));
    }

    let tag = match &query.tag {
        Some(tag) => validate::tags(std::slice::from_ref(tag))?.pop(),
        None => None,
    };

    let mut tx = db::scoped_tx(&state.pool, org_id, user.user_id).await?;
    let rows: Vec<ContextSummary> = sqlx::query_as(
        "SELECT id, team_id, title, tags, updated_by, updated_at FROM contexts \
         WHERE org_id = $1 AND team_id = $2 AND ($5::text IS NULL OR tags @> ARRAY[$5::text]) \
         ORDER BY updated_at DESC, id LIMIT $3 OFFSET $4",
    )
    .bind(org_id)
    .bind(team_id)
    .bind(limit)
    .bind(offset)
    .bind(tag)
    .fetch_all(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(HttpResponse::Ok().json(rows))
}

async fn get_context(
    state: web::Data<AppState>,
    user: AuthUser,
    path: web::Path<(Uuid, Uuid)>,
) -> ApiResult<HttpResponse> {
    let (org_id, context_id) = path.into_inner();
    access::require_org_member(&state.pool, org_id, user.user_id).await?;

    let mut tx = db::scoped_tx(&state.pool, org_id, user.user_id).await?;
    let row: Option<ContextRow> = sqlx::query_as(
        "SELECT id, org_id, team_id, title, content, tags, created_by, updated_by, created_at, updated_at \
         FROM contexts WHERE id = $1",
    )
    .bind(context_id)
    .fetch_optional(&mut *tx)
    .await?;
    let row = row.ok_or(ApiError::NotFound)?;
    audit::record(
        &mut *tx,
        AuditEvent {
            org_id: Some(org_id),
            actor: user.user_id,
            action: "context.read",
            resource_type: "context",
            resource_id: Some(context_id),
            details: serde_json::json!({ "team_id": row.team_id }),
        },
    )
    .await?;
    tx.commit().await?;
    Ok(HttpResponse::Ok().json(row))
}

async fn update_context(
    state: web::Data<AppState>,
    user: WriteUser,
    path: web::Path<(Uuid, Uuid)>,
    body: web::Json<ContextInput>,
) -> ApiResult<HttpResponse> {
    let (org_id, context_id) = path.into_inner();
    access::require_org_member(&state.pool, org_id, user.user_id).await?;
    let input = body.into_inner().validate()?;

    let mut tx = db::scoped_tx(&state.pool, org_id, user.user_id).await?;
    let (team_id, title, created_by) = readable_context(&mut tx, context_id).await?;
    let role = access::require_team_role(&state.pool, org_id, team_id, user.user_id, TeamRole::Agent).await?;
    require_title_access(
        &state,
        TitleWrite {
            org_id,
            team_id,
            user_id: user.user_id,
            role,
            context_id: Some(context_id),
            operation: "update",
            current: Some(&title),
            new: Some(&input.title),
            created_by: Some(created_by),
        },
    )
    .await?;
    check_policy_page(&input.title, &input.content)?;
    // Serializes concurrent updates so PostgreSQL and Qdrant end up holding
    // the same version. Taken after the role check: under RLS, FOR UPDATE
    // also applies the UPDATE policy and would hide the row from readers.
    let current: Option<(String, DateTime<Utc>)> =
        sqlx::query_as("SELECT embedding_hash, updated_at FROM contexts WHERE id = $1 FOR UPDATE")
            .bind(context_id)
            .fetch_optional(&mut *tx)
            .await?;
    // A concurrent delete may have committed while this request waited.
    let (old_hash, updated_at) = current.ok_or(ApiError::NotFound)?;
    if input.base_updated_at.is_some_and(|base| base != updated_at) {
        return Err(ApiError::Conflict("context was changed since it was loaded".to_owned()));
    }

    let new_hash = embedding_input_hash(&input.title, &input.content, state.embedder.model_id());
    // Only chunks whose text changed go through the model: embedding a long
    // page in full on every edit is what costs time and memory.
    let (chunks, embedded_chunks) = if new_hash == old_hash {
        (None, 0)
    } else {
        let known = state
            .vectors
            .context_vectors(org_id, context_id)
            .await
            .map_err(vector_store_unavailable)?;
        let (chunks, embedded) =
            vectors::embed_context_reusing(state.embedder.as_ref(), &input.title, &input.content, known)
                .await
                .map_err(embedding_unavailable)?;
        (Some(chunks), embedded)
    };

    let row: ContextRow = sqlx::query_as(
        "UPDATE contexts SET title = $2, content = $3, tags = $4, embedding_hash = $5, embedding_model = $6, \
                chunk_count = COALESCE($7, chunk_count), updated_by = $8, updated_at = now() \
         WHERE id = $1 \
         RETURNING id, org_id, team_id, title, content, tags, created_by, updated_by, created_at, updated_at",
    )
    .bind(context_id)
    .bind(&input.title)
    .bind(&input.content)
    .bind(&input.tags)
    .bind(&new_hash)
    .bind(state.embedder.model_id())
    .bind(
        chunks
            .as_ref()
            .map(|c| i32::try_from(c.len()))
            .transpose()
            .map_err(anyhow::Error::from)?,
    )
    .bind(user.user_id)
    .fetch_one(&mut *tx)
    .await?;
    replace_links(&mut tx, org_id, context_id, &input.content).await?;
    if is_policy_page_title(&input.title) {
        let saved = PolicyChange::Saved(&input.content);
        sync_policy(&mut tx, org_id, team_id, user.user_id, context_id, saved).await?;
    } else if is_policy_page_title(&title) {
        sync_policy(
            &mut tx,
            org_id,
            team_id,
            user.user_id,
            context_id,
            PolicyChange::Removed,
        )
        .await?;
    }
    audit::record(
        &mut *tx,
        AuditEvent {
            org_id: Some(org_id),
            actor: user.user_id,
            action: "context.update",
            resource_type: "context",
            resource_id: Some(context_id),
            details: serde_json::json!({
                "team_id": team_id,
                "reembedded": chunks.is_some(),
                "embedded_chunks": embedded_chunks,
            }),
        },
    )
    .await?;
    if let Some(chunks) = chunks {
        state
            .vectors
            .replace_context(org_id, team_id, context_id, chunks)
            .await
            .map_err(vector_store_unavailable)?;
    }
    tx.commit().await?;
    Ok(HttpResponse::Ok().json(row))
}

async fn delete_context(
    state: web::Data<AppState>,
    user: WriteUser,
    path: web::Path<(Uuid, Uuid)>,
) -> ApiResult<HttpResponse> {
    let (org_id, context_id) = path.into_inner();
    access::require_org_member(&state.pool, org_id, user.user_id).await?;

    let mut tx = db::scoped_tx(&state.pool, org_id, user.user_id).await?;
    let (team_id, title, created_by) = readable_context(&mut tx, context_id).await?;
    let role = access::require_team_role(&state.pool, org_id, team_id, user.user_id, TeamRole::Writer).await?;
    require_title_access(
        &state,
        TitleWrite {
            org_id,
            team_id,
            user_id: user.user_id,
            role,
            context_id: Some(context_id),
            operation: "delete",
            current: Some(&title),
            new: None,
            created_by: Some(created_by),
        },
    )
    .await?;

    // Moves the context to the trash; restoring it re-embeds the content.
    let trashed = sqlx::query(
        "INSERT INTO context_trash (id, org_id, team_id, title, content, tags, created_by, created_at, \
                                    updated_by, updated_at, deleted_by) \
         SELECT id, org_id, team_id, title, content, tags, created_by, created_at, updated_by, updated_at, $2 \
         FROM contexts WHERE id = $1",
    )
    .bind(context_id)
    .bind(user.user_id)
    .execute(&mut *tx)
    .await?
    .rows_affected();
    // A concurrent delete may have committed while this request waited.
    if trashed == 0 {
        return Err(ApiError::NotFound);
    }
    sqlx::query("DELETE FROM contexts WHERE id = $1")
        .bind(context_id)
        .execute(&mut *tx)
        .await?;
    if is_policy_page_title(&title) {
        sync_policy(
            &mut tx,
            org_id,
            team_id,
            user.user_id,
            context_id,
            PolicyChange::Removed,
        )
        .await?;
    }
    audit::record(
        &mut *tx,
        AuditEvent {
            org_id: Some(org_id),
            actor: user.user_id,
            action: "context.delete",
            resource_type: "context",
            resource_id: Some(context_id),
            details: serde_json::json!({ "team_id": team_id, "trashed": true }),
        },
    )
    .await?;
    tx.commit().await?;

    // After commit: leftover points are filtered out by search, whereas
    // deleting them first could leave a live context unsearchable.
    if let Err(err) = state.vectors.delete_context(org_id, context_id).await {
        tracing::warn!(
            event = "vector_delete_failed",
            component = LOG_COMPONENT,
            context_id = %context_id,
            error = %format!("{err:#}"),
            "orphan vectors left after context delete"
        );
    }
    Ok(HttpResponse::NoContent().finish())
}

#[derive(Serialize, sqlx::FromRow)]
pub(crate) struct LinkedContext {
    pub id: Uuid,
    pub team_id: Uuid,
    pub title: String,
}

#[derive(Serialize)]
struct RelatedContext {
    #[serde(flatten)]
    context: LinkedContext,
    score: f32,
}

#[derive(Serialize)]
struct ContextLinks {
    /// Contexts this one links to with `[[Title]]`.
    outgoing: Vec<LinkedContext>,
    /// Contexts that link to this one.
    backlinks: Vec<LinkedContext>,
    /// Semantically similar contexts.
    related: Vec<RelatedContext>,
}

/// Links and related contexts for one context. Returns titles only, like
/// listing, so it is not audited as a content read.
async fn context_links(
    state: web::Data<AppState>,
    user: AuthUser,
    path: web::Path<(Uuid, Uuid)>,
) -> ApiResult<HttpResponse> {
    let (org_id, context_id) = path.into_inner();
    access::require_org_member(&state.pool, org_id, user.user_id).await?;
    let teams = access::readable_teams(&state.pool, org_id, user.user_id).await?;

    let mut tx = db::scoped_tx(&state.pool, org_id, user.user_id).await?;
    readable_context(&mut tx, context_id).await?;
    let outgoing: Vec<LinkedContext> = sqlx::query_as(
        "SELECT DISTINCT c.id, c.team_id, c.title FROM context_links l \
         JOIN contexts c ON c.org_id = l.org_id AND lower(c.title) = l.target_key \
         WHERE l.source_id = $1 AND c.id <> $1 ORDER BY c.title, c.id",
    )
    .bind(context_id)
    .fetch_all(&mut *tx)
    .await?;
    let backlinks: Vec<LinkedContext> = sqlx::query_as(
        "SELECT DISTINCT s.id, s.team_id, s.title FROM contexts t \
         JOIN context_links l ON l.org_id = t.org_id AND l.target_key = lower(t.title) \
         JOIN contexts s ON s.id = l.source_id \
         WHERE t.id = $1 AND s.id <> $1 ORDER BY s.title, s.id",
    )
    .bind(context_id)
    .fetch_all(&mut *tx)
    .await?;

    let neighbors = if teams.is_empty() {
        Vec::new()
    } else {
        state
            .vectors
            .neighbors(org_id, &teams, &[context_id], RELATED_LIMIT, DEFAULT_MIN_SCORE)
            .await
            .map_err(|err| {
                tracing::error!(event = "vector_search_failed", component = LOG_COMPONENT, error = %format!("{err:#}"), "neighbor search failed");
                ApiError::Unavailable("vector store")
            })?
    };
    // Re-check neighbors under RLS before returning their titles.
    let ids: Vec<Uuid> = neighbors.iter().map(|n| n.target).collect();
    let rows: Vec<LinkedContext> = sqlx::query_as("SELECT id, team_id, title FROM contexts WHERE id = ANY($1)")
        .bind(&ids)
        .fetch_all(&mut *tx)
        .await?;
    tx.commit().await?;
    let mut rows: HashMap<Uuid, LinkedContext> = rows.into_iter().map(|r| (r.id, r)).collect();
    let related = neighbors
        .into_iter()
        .filter_map(|n| {
            let context = rows.remove(&n.target).filter(|r| teams.contains(&r.team_id))?;
            Some(RelatedContext {
                context,
                score: n.score,
            })
        })
        .collect();

    Ok(HttpResponse::Ok().json(ContextLinks {
        outgoing,
        backlinks,
        related,
    }))
}
