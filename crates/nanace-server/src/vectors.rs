//! Qdrant storage for context chunk embeddings.
//!
//! One collection per organization (`contexts_<org uuid>`), so orgs never share
//! an index. Every point carries `org_id` and `team_id`; searches always filter
//! on both, using team ids derived from PostgreSQL memberships. Results are
//! re-checked against PostgreSQL (with RLS) before they are returned, so stale
//! points can never leak content.

use std::collections::HashMap;

use anyhow::Context;
use nanace_core::{chunk_markdown, embedding_input_hash};
use nanace_embed::{EmbedError, Embedder};
use qdrant_client::qdrant::point_id::PointIdOptions;
use qdrant_client::qdrant::value::Kind;
use qdrant_client::qdrant::vector_output::Vector;
use qdrant_client::qdrant::{
    Condition, CreateCollectionBuilder, CreateFieldIndexCollectionBuilder, DeletePointsBuilder, Distance, FieldType,
    Filter, GetPointsBuilder, PayloadIncludeSelector, PointId, PointStruct, QueryBatchPointsBuilder,
    QueryPointsBuilder, Range, ScrollPointsBuilder, UpsertPointsBuilder, VectorParamsBuilder,
};
use qdrant_client::{Payload, Qdrant};
use uuid::Uuid;

use crate::CHUNK_MAX_BYTES;

/// Namespace for deterministic point ids: `uuid_v5(NS, "<context>:<chunk>")`.
/// Re-indexing a context overwrites its points in place.
const POINT_NAMESPACE: Uuid = Uuid::from_u128(0x6e61_6e61_6365_4000_8000_0000_6374_7873);

pub struct Chunk {
    pub text: String,
    pub vector: Vec<f32>,
    /// [`embedding_input_hash`] of what `vector` was computed from; stored
    /// with the point so a later update can reuse the vector.
    pub input_hash: String,
}

/// Vectors a context already has in Qdrant, keyed by [`Chunk::input_hash`].
pub type KnownVectors = HashMap<String, Vec<f32>>;

/// Points read per Qdrant request when loading a context's vectors.
const SCROLL_PAGE: u32 = 256;

pub struct ChunkHit {
    pub context_id: Uuid,
    pub score: f32,
    pub text: String,
}

/// A semantically similar context, found from `source`'s first chunk.
pub struct Neighbor {
    pub source: Uuid,
    pub target: Uuid,
    pub score: f32,
}

/// Contexts per Qdrant request when computing neighbors.
const NEIGHBOR_BATCH: usize = 128;
/// Chunk hits fetched per requested neighbor; several chunks of one context
/// can be the closest.
const NEIGHBOR_OVERFETCH: u64 = 4;

pub struct VectorStore {
    client: Qdrant,
    dimensions: u64,
}

/// Chunks and embeds a context. The title is prepended to every chunk so each
/// chunk carries the document's topic; blank content still gets one chunk so
/// the context is searchable by title.
pub async fn embed_context(embedder: &dyn Embedder, title: &str, content: &str) -> Result<Vec<Chunk>, EmbedError> {
    let (chunks, _) = embed_context_reusing(embedder, title, content, KnownVectors::new()).await?;
    Ok(chunks)
}

/// [`embed_context`] that runs the model only for chunks missing from
/// `known`, so editing a long page costs as much as the part that changed.
/// Also returns how many chunks were embedded.
pub async fn embed_context_reusing(
    embedder: &dyn Embedder,
    title: &str,
    content: &str,
    mut known: KnownVectors,
) -> Result<(Vec<Chunk>, usize), EmbedError> {
    let mut texts = chunk_markdown(content, CHUNK_MAX_BYTES);
    if texts.is_empty() {
        texts.push(String::new());
    }
    let hashes: Vec<String> = texts
        .iter()
        .map(|t| embedding_input_hash(title, t, embedder.model_id()))
        .collect();
    let mut missing: Vec<&str> = Vec::new();
    let mut inputs = Vec::new();
    for (text, hash) in texts.iter().zip(&hashes) {
        if !known.contains_key(hash) && !missing.contains(&hash.as_str()) {
            missing.push(hash);
            inputs.push(format!("{title}\n\n{text}"));
        }
    }
    let embedded = missing.len();
    let vectors = if inputs.is_empty() {
        Vec::new()
    } else {
        embedder.embed_passages(inputs).await?
    };
    if vectors.len() != embedded {
        return Err(EmbedError::CountMismatch {
            expected: embedded,
            got: vectors.len(),
        });
    }
    let missing: Vec<String> = missing.into_iter().map(str::to_owned).collect();
    known.extend(missing.into_iter().zip(vectors));
    let chunks = texts
        .into_iter()
        .zip(hashes)
        .map(|(text, input_hash)| {
            let vector = known
                .get(&input_hash)
                .cloned()
                .ok_or(EmbedError::CountMismatch { expected: 1, got: 0 })?;
            Ok(Chunk {
                text,
                vector,
                input_hash,
            })
        })
        .collect::<Result<Vec<_>, EmbedError>>()?;
    Ok((chunks, embedded))
}

pub fn collection_name(org_id: Uuid) -> String {
    format!("contexts_{}", org_id.simple())
}

fn team_filter(org_id: Uuid, team_ids: &[Uuid]) -> Vec<Condition> {
    let teams: Vec<String> = team_ids.iter().map(Uuid::to_string).collect();
    vec![
        Condition::matches("org_id", org_id.to_string()),
        Condition::matches("team_id", teams),
    ]
}

fn payload_string(payload: &HashMap<String, qdrant_client::qdrant::Value>, key: &str) -> Option<String> {
    match payload.get(key).and_then(|v| v.kind.as_ref()) {
        Some(Kind::StringValue(s)) => Some(s.clone()),
        _ => None,
    }
}

fn point_id(context_id: Uuid, chunk_index: usize) -> String {
    Uuid::new_v5(&POINT_NAMESPACE, format!("{context_id}:{chunk_index}").as_bytes()).to_string()
}

impl VectorStore {
    pub fn connect(url: &str, dimensions: usize) -> anyhow::Result<Self> {
        let client = Qdrant::from_url(url)
            .skip_compatibility_check()
            .build()
            .context("failed to build Qdrant client")?;
        Ok(Self {
            client,
            dimensions: u64::try_from(dimensions).context("embedding dimensions overflow u64")?,
        })
    }

    pub async fn health(&self) -> anyhow::Result<()> {
        self.client.health_check().await.context("Qdrant health check failed")?;
        Ok(())
    }

    /// Creates the org collection and its payload indexes if missing.
    pub async fn ensure_collection(&self, org_id: Uuid) -> anyhow::Result<()> {
        let name = collection_name(org_id);
        if self.client.collection_exists(&name).await? {
            return Ok(());
        }
        let created = self
            .client
            .create_collection(
                CreateCollectionBuilder::new(&name)
                    .vectors_config(VectorParamsBuilder::new(self.dimensions, Distance::Cosine)),
            )
            .await;
        if let Err(err) = created {
            // A concurrent request may have created it first.
            if !self.client.collection_exists(&name).await? {
                return Err(err).context("failed to create Qdrant collection");
            }
        }
        for (field, kind) in [
            ("team_id", FieldType::Keyword),
            ("context_id", FieldType::Keyword),
            ("chunk_index", FieldType::Integer),
        ] {
            self.client
                .create_field_index(CreateFieldIndexCollectionBuilder::new(&name, field, kind).wait(true))
                .await
                .with_context(|| format!("failed to index payload field {field}"))?;
        }
        Ok(())
    }

    /// Writes `chunks` as the context's complete point set. New points are
    /// upserted before stale ones are removed, so the context stays searchable
    /// throughout.
    pub async fn replace_context(
        &self,
        org_id: Uuid,
        team_id: Uuid,
        context_id: Uuid,
        chunks: Vec<Chunk>,
    ) -> anyhow::Result<()> {
        self.ensure_collection(org_id).await?;
        let name = collection_name(org_id);
        let chunk_count = chunks.len();
        let points = chunks
            .into_iter()
            .enumerate()
            .map(|(index, chunk)| {
                let payload = Payload::try_from(serde_json::json!({
                    "org_id": org_id.to_string(),
                    "team_id": team_id.to_string(),
                    "context_id": context_id.to_string(),
                    "chunk_index": index,
                    "text": chunk.text,
                    "input_hash": chunk.input_hash,
                }))
                .context("chunk payload is not a JSON object")?;
                Ok(PointStruct::new(point_id(context_id, index), chunk.vector, payload))
            })
            .collect::<anyhow::Result<Vec<_>>>()?;
        if !points.is_empty() {
            self.client
                .upsert_points(UpsertPointsBuilder::new(&name, points).wait(true))
                .await
                .context("failed to upsert context points")?;
        }
        let stale_from = i64::try_from(chunk_count).context("chunk count overflows i64")?;
        self.client
            .delete_points(
                DeletePointsBuilder::new(&name)
                    .points(Filter::must([
                        Condition::matches("context_id", context_id.to_string()),
                        Condition::range(
                            "chunk_index",
                            Range {
                                gte: Some(stale_from as f64),
                                ..Default::default()
                            },
                        ),
                    ]))
                    .wait(true),
            )
            .await
            .context("failed to delete stale context points")?;
        Ok(())
    }

    /// The context's stored vectors by the hash of their embedding input.
    /// Points written before the hash was stored are left out, as are vectors
    /// of another size: the caller embeds those chunks again.
    pub async fn context_vectors(&self, org_id: Uuid, context_id: Uuid) -> anyhow::Result<KnownVectors> {
        let name = collection_name(org_id);
        let mut known = KnownVectors::new();
        if !self.client.collection_exists(&name).await? {
            return Ok(known);
        }
        let mut offset: Option<PointId> = None;
        loop {
            let mut request = ScrollPointsBuilder::new(&name)
                .filter(Filter::must([Condition::matches("context_id", context_id.to_string())]))
                .limit(SCROLL_PAGE)
                .with_vectors(true)
                .with_payload(PayloadIncludeSelector::new(vec!["input_hash".to_owned()]));
            if let Some(offset) = offset {
                request = request.offset(offset);
            }
            let page = self
                .client
                .scroll(request)
                .await
                .context("failed to read context vectors")?;
            for point in page.result {
                let Some(hash) = payload_string(&point.payload, "input_hash") else {
                    continue;
                };
                let Some(Vector::Dense(dense)) = point.vectors.and_then(|v| v.get_vector()) else {
                    continue;
                };
                if u64::try_from(dense.data.len()).is_ok_and(|len| len == self.dimensions) {
                    known.insert(hash, dense.data);
                }
            }
            offset = page.next_page_offset;
            if offset.is_none() {
                return Ok(known);
            }
        }
    }

    /// Deletes the org's collection, if any.
    pub async fn delete_collection(&self, org_id: Uuid) -> anyhow::Result<()> {
        let name = collection_name(org_id);
        if self.client.collection_exists(&name).await? {
            self.client
                .delete_collection(&name)
                .await
                .context("failed to delete Qdrant collection")?;
        }
        Ok(())
    }

    /// Deletes the org's collection (if any) and creates it again empty, with
    /// the current embedding dimensions.
    pub async fn recreate_collection(&self, org_id: Uuid) -> anyhow::Result<()> {
        let name = collection_name(org_id);
        if self.client.collection_exists(&name).await? {
            self.client
                .delete_collection(&name)
                .await
                .context("failed to delete Qdrant collection")?;
        }
        self.ensure_collection(org_id).await
    }

    pub async fn delete_context(&self, org_id: Uuid, context_id: Uuid) -> anyhow::Result<()> {
        let name = collection_name(org_id);
        if !self.client.collection_exists(&name).await? {
            return Ok(());
        }
        self.client
            .delete_points(
                DeletePointsBuilder::new(&name)
                    .points(Filter::must([Condition::matches("context_id", context_id.to_string())]))
                    .wait(true),
            )
            .await
            .context("failed to delete context points")?;
        Ok(())
    }

    /// Nearest chunks restricted to `team_ids`. `team_ids` must be non-empty.
    pub async fn search(
        &self,
        org_id: Uuid,
        team_ids: &[Uuid],
        vector: Vec<f32>,
        limit: u64,
    ) -> anyhow::Result<Vec<ChunkHit>> {
        anyhow::ensure!(!team_ids.is_empty(), "search requires at least one team");
        let name = collection_name(org_id);
        if !self.client.collection_exists(&name).await? {
            return Ok(Vec::new());
        }
        let response = self
            .client
            .query(
                QueryPointsBuilder::new(&name)
                    .query(vector)
                    .filter(Filter::must(team_filter(org_id, team_ids)))
                    .limit(limit)
                    .with_payload(true),
            )
            .await
            .context("Qdrant query failed")?;

        Ok(response
            .result
            .into_iter()
            .filter_map(|point| {
                Some(ChunkHit {
                    context_id: payload_string(&point.payload, "context_id")?.parse().ok()?,
                    score: point.score,
                    text: payload_string(&point.payload, "text")?,
                })
            })
            .collect())
    }

    /// Up to `per_context` most similar other contexts for each of
    /// `context_ids`, restricted to `team_ids` and scoring at least
    /// `min_score`. Each context is represented by its first chunk; contexts
    /// without stored vectors are skipped. `team_ids` must be non-empty.
    pub async fn neighbors(
        &self,
        org_id: Uuid,
        team_ids: &[Uuid],
        context_ids: &[Uuid],
        per_context: u64,
        min_score: f32,
    ) -> anyhow::Result<Vec<Neighbor>> {
        anyhow::ensure!(!team_ids.is_empty(), "neighbor search requires at least one team");
        let name = collection_name(org_id);
        if context_ids.is_empty() || !self.client.collection_exists(&name).await? {
            return Ok(Vec::new());
        }
        let mut neighbors = Vec::new();
        for batch in context_ids.chunks(NEIGHBOR_BATCH) {
            let by_point: HashMap<String, Uuid> = batch.iter().map(|&id| (point_id(id, 0), id)).collect();
            let ids: Vec<PointId> = by_point.keys().map(|p| PointId::from(p.clone())).collect();
            // Fetch vectors first: querying by a point id that was deleted
            // concurrently would fail the whole batch.
            let points = self
                .client
                .get_points(GetPointsBuilder::new(&name, ids).with_vectors(true).with_payload(false))
                .await
                .context("failed to fetch context vectors")?;
            let mut sources = Vec::new();
            let mut queries = Vec::new();
            for point in points.result {
                let Some(PointIdOptions::Uuid(pid)) = point.id.and_then(|id| id.point_id_options) else {
                    continue;
                };
                let Some(&source) = by_point.get(&pid) else { continue };
                let Some(Vector::Dense(dense)) = point.vectors.and_then(|v| v.get_vector()) else {
                    continue;
                };
                sources.push(source);
                queries.push(
                    QueryPointsBuilder::new(&name)
                        .query(dense.data)
                        .filter(Filter {
                            must: team_filter(org_id, team_ids),
                            must_not: vec![Condition::matches("context_id", source.to_string())],
                            ..Default::default()
                        })
                        .limit(per_context * NEIGHBOR_OVERFETCH)
                        .score_threshold(min_score)
                        .with_payload(PayloadIncludeSelector::new(vec!["context_id".to_owned()]))
                        .build(),
                );
            }
            if queries.is_empty() {
                continue;
            }
            let response = self
                .client
                .query_batch(QueryBatchPointsBuilder::new(&name, queries))
                .await
                .context("Qdrant batch query failed")?;
            for (source, result) in sources.into_iter().zip(response.result) {
                let mut seen: Vec<Uuid> = Vec::new();
                for point in result.result {
                    let Some(target) = payload_string(&point.payload, "context_id").and_then(|s| s.parse().ok()) else {
                        continue;
                    };
                    if seen.contains(&target) {
                        continue;
                    }
                    seen.push(target);
                    neighbors.push(Neighbor {
                        source,
                        target,
                        score: point.score,
                    });
                    if seen.len() as u64 == per_context {
                        break;
                    }
                }
            }
        }
        Ok(neighbors)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn point_ids_are_stable_and_distinct() {
        let ctx = Uuid::from_u128(1);
        assert_eq!(point_id(ctx, 0), point_id(ctx, 0));
        assert_ne!(point_id(ctx, 0), point_id(ctx, 1));
        assert_ne!(point_id(ctx, 0), point_id(Uuid::from_u128(2), 0));
    }

    fn known(chunks: &[Chunk]) -> KnownVectors {
        chunks
            .iter()
            .map(|c| (c.input_hash.clone(), c.vector.clone()))
            .collect()
    }

    #[tokio::test]
    async fn only_changed_chunks_are_embedded() {
        let embedder = nanace_embed::HashingEmbedder::new(16);
        let section = |n: usize| format!("# Section {n}\n\n{}", format!("word{n} ").repeat(200));
        let old: String = (0..6).map(section).collect::<Vec<_>>().join("\n\n");
        let stored = embed_context(&embedder, "Index", &old).await.unwrap();
        assert!(stored.len() >= 6);

        // Appending leaves every earlier chunk as it was.
        let new = format!("{old}\n\n{}", section(6));
        let (chunks, embedded) = embed_context_reusing(&embedder, "Index", &new, known(&stored))
            .await
            .unwrap();
        assert_eq!(embedded, chunks.len() - stored.len());
        assert!(embedded > 0 && embedded < stored.len());

        // The result is what embedding the whole page gives.
        let full = embed_context(&embedder, "Index", &new).await.unwrap();
        assert_eq!(chunks.len(), full.len());
        for (reused, fresh) in chunks.iter().zip(&full) {
            assert_eq!(reused.text, fresh.text);
            assert_eq!(reused.vector, fresh.vector);
            assert_eq!(reused.input_hash, fresh.input_hash);
        }

        // Nothing changed: the model is not run at all.
        let (_, embedded) = embed_context_reusing(&embedder, "Index", &new, known(&full))
            .await
            .unwrap();
        assert_eq!(embedded, 0);
    }

    #[tokio::test]
    async fn a_new_title_embeds_every_chunk_again() {
        // The title is part of each chunk's input, so no stored vector fits.
        let embedder = nanace_embed::HashingEmbedder::new(16);
        let content = "# One\n\nalpha\n\n# Two\n\nbeta";
        let stored = embed_context(&embedder, "Old title", content).await.unwrap();
        let (chunks, embedded) = embed_context_reusing(&embedder, "New title", content, known(&stored))
            .await
            .unwrap();
        assert_eq!(embedded, chunks.len());
    }

    #[tokio::test]
    async fn repeated_chunks_are_embedded_once() {
        let embedder = nanace_embed::HashingEmbedder::new(16);
        let block = "same ".repeat(250);
        let content = format!("# A\n\n{block}\n\n# A\n\n{block}");
        let (chunks, embedded) = embed_context_reusing(&embedder, "T", &content, KnownVectors::new())
            .await
            .unwrap();
        assert_eq!((chunks.len(), embedded), (2, 1));
        assert_eq!(chunks[0].vector, chunks[1].vector);
    }

    #[test]
    fn collection_name_is_per_org() {
        let org = Uuid::parse_str("0f8fad5b-d9cb-469f-a165-70867728950e").unwrap();
        assert_eq!(collection_name(org), "contexts_0f8fad5bd9cb469fa16570867728950e");
    }
}
