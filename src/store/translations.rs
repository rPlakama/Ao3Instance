//! Translation cache and run ledger.
//!
//! One row per translated *block*, keyed by the SHA-256 of the sanitized source
//! fragment. A refreshed chapter therefore invalidates only the paragraphs that
//! changed, and a paragraph repeated inside a chapter is translated once.

use sqlx::Row;

use super::{Store, now_secs};
use crate::error::{Error, Result};

/// One translated block about to be cached.
pub struct NewTranslationBlock<'a> {
    /// `title`, `body` or `notes`.
    pub kind: &'a str,
    /// SHA-256 of the sanitized source fragment.
    pub block_hash: &'a str,
    /// Translated HTML (already sanitized by the caller).
    pub html: &'a str,
}

/// A translation block read back from SQLite.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredTranslationBlock {
    pub kind: String,
    pub block_hash: String,
    pub html: String,
    /// Unix seconds when this block was cached.
    pub created_at: i64,
}

/// One translation job attempt, shown on Diagnostics and preferences.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TranslationRunRow {
    pub id: i64,
    pub at: i64,
    pub work_id: String,
    pub chapter_idx: i64,
    pub target_lang: String,
    pub engine: String,
    pub blocks: i64,
    pub chars: i64,
    pub latency_ms: i64,
    pub outcome: String,
    pub error: Option<String>,
}

/// Inputs for [`Store::record_translation_run`].
pub struct NewTranslationRun<'a> {
    pub work_id: &'a str,
    pub chapter_idx: i64,
    pub target_lang: &'a str,
    pub engine: &'a str,
    pub blocks: i64,
    pub chars: i64,
    pub latency_ms: i64,
    /// `done`, `failed` or `cancelled`.
    pub outcome: &'a str,
    pub error: Option<&'a str>,
}

impl Store {
    /// Reads every cached block for one chapter/engine/language.
    pub async fn get_translation_blocks(
        &self,
        work_id: &str,
        chapter_idx: i64,
        target_lang: &str,
        engine: &str,
    ) -> Result<Vec<StoredTranslationBlock>> {
        let rows = sqlx::query(
            "SELECT kind, block_hash, html, created_at FROM translation_blocks
             WHERE work_id = ?1 AND chapter_idx = ?2 AND target_lang = ?3 AND engine = ?4",
        )
        .bind(work_id)
        .bind(chapter_idx)
        .bind(target_lang)
        .bind(engine)
        .fetch_all(&self.pool)
        .await
        .map_err(|e| Error::Store(format!("select translation blocks: {e}")))?;
        Ok(rows
            .into_iter()
            .map(|row| StoredTranslationBlock {
                kind: row.get("kind"),
                block_hash: row.get("block_hash"),
                html: row.get("html"),
                created_at: row.get("created_at"),
            })
            .collect())
    }

    /// Upserts a batch of translated blocks in one transaction.
    pub async fn put_translation_blocks(
        &self,
        work_id: &str,
        chapter_idx: i64,
        target_lang: &str,
        engine: &str,
        blocks: &[NewTranslationBlock<'_>],
    ) -> Result<()> {
        if blocks.is_empty() {
            return Ok(());
        }
        let created_at = now_secs();
        let mut tx = self
            .pool
            .begin()
            .await
            .map_err(|e| Error::Store(format!("begin translation tx: {e}")))?;
        for block in blocks {
            sqlx::query(
                "INSERT INTO translation_blocks
                   (work_id, chapter_idx, target_lang, engine, kind, block_hash, html, created_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
                 ON CONFLICT(work_id, chapter_idx, target_lang, engine, kind, block_hash)
                 DO UPDATE SET html = excluded.html, created_at = excluded.created_at",
            )
            .bind(work_id)
            .bind(chapter_idx)
            .bind(target_lang)
            .bind(engine)
            .bind(block.kind)
            .bind(block.block_hash)
            .bind(block.html)
            .bind(created_at)
            .execute(&mut *tx)
            .await
            .map_err(|e| Error::Store(format!("insert translation block: {e}")))?;
        }
        tx.commit()
            .await
            .map_err(|e| Error::Store(format!("commit translation tx: {e}")))?;
        Ok(())
    }

    /// Removes one chapter's cache for one engine/language.
    pub async fn delete_translation_blocks(
        &self,
        work_id: &str,
        chapter_idx: i64,
        target_lang: &str,
        engine: &str,
    ) -> Result<u64> {
        let result = sqlx::query(
            "DELETE FROM translation_blocks
             WHERE work_id = ?1 AND chapter_idx = ?2 AND target_lang = ?3 AND engine = ?4",
        )
        .bind(work_id)
        .bind(chapter_idx)
        .bind(target_lang)
        .bind(engine)
        .execute(&self.pool)
        .await
        .map_err(|e| Error::Store(format!("delete translation blocks: {e}")))?;
        Ok(result.rows_affected())
    }

    /// Drops every cached translation (keeps the run ledger).
    pub async fn delete_all_translations(&self) -> Result<u64> {
        let result = sqlx::query("DELETE FROM translation_blocks")
            .execute(&self.pool)
            .await
            .map_err(|e| Error::Store(format!("delete all translations: {e}")))?;
        Ok(result.rows_affected())
    }

    /// Number of cached blocks, shown on preferences and Diagnostics.
    pub async fn count_translation_blocks(&self) -> Result<i64> {
        let row = sqlx::query("SELECT COUNT(*) AS count FROM translation_blocks")
            .fetch_one(&self.pool)
            .await
            .map_err(|e| Error::Store(format!("count translation blocks: {e}")))?;
        Ok(row.get::<i64, _>("count"))
    }

    /// Appends a run and prunes the ledger to the retention window.
    pub async fn record_translation_run(&self, run: &NewTranslationRun<'_>) -> Result<()> {
        sqlx::query(
            "INSERT INTO translation_runs
               (at, work_id, chapter_idx, target_lang, engine, blocks, chars, latency_ms,
                outcome, error)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
        )
        .bind(now_secs())
        .bind(run.work_id)
        .bind(run.chapter_idx)
        .bind(run.target_lang)
        .bind(run.engine)
        .bind(run.blocks)
        .bind(run.chars)
        .bind(run.latency_ms)
        .bind(run.outcome)
        .bind(run.error)
        .execute(&self.pool)
        .await
        .map_err(|e| Error::Store(format!("insert translation run: {e}")))?;
        sqlx::query(
            "DELETE FROM translation_runs WHERE id NOT IN (
                 SELECT id FROM translation_runs ORDER BY at DESC, id DESC LIMIT ?1
             )",
        )
        .bind(crate::consts::TRANSLATION_RUN_RETENTION)
        .execute(&self.pool)
        .await
        .map_err(|e| Error::Store(format!("prune translation runs: {e}")))?;
        Ok(())
    }

    /// Most recent translation runs, newest first.
    pub async fn recent_translation_runs(&self, limit: i64) -> Result<Vec<TranslationRunRow>> {
        let rows = sqlx::query(
            "SELECT id, at, work_id, chapter_idx, target_lang, engine, blocks, chars,
                    latency_ms, outcome, error
             FROM translation_runs ORDER BY at DESC, id DESC LIMIT ?1",
        )
        .bind(limit.clamp(1, 200))
        .fetch_all(&self.pool)
        .await
        .map_err(|e| Error::Store(format!("select translation runs: {e}")))?;
        Ok(rows
            .into_iter()
            .map(|row| TranslationRunRow {
                id: row.get("id"),
                at: row.get("at"),
                work_id: row.get("work_id"),
                chapter_idx: row.get("chapter_idx"),
                target_lang: row.get("target_lang"),
                engine: row.get("engine"),
                blocks: row.get("blocks"),
                chars: row.get("chars"),
                latency_ms: row.get("latency_ms"),
                outcome: row.get("outcome"),
                error: row.get("error"),
            })
            .collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::sha256_hex;

    async fn store(tag: &str) -> Store {
        let dir = std::env::temp_dir().join(format!("ao3i-tr-store-{}-{tag}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let pool = crate::db::open(&dir.join("t.db")).await.unwrap();
        Store::new(pool)
    }

    #[tokio::test]
    async fn blocks_round_trip_keyed_by_hash() {
        let store = store("blocks").await;
        let hash = sha256_hex(b"<p>hello</p>");
        store
            .put_translation_blocks(
                "42",
                1,
                "pt-BR",
                "ollama:translategemma:4b",
                &[NewTranslationBlock {
                    kind: "body",
                    block_hash: &hash,
                    html: "<p>olá</p>",
                }],
            )
            .await
            .unwrap();
        let blocks = store
            .get_translation_blocks("42", 1, "pt-BR", "ollama:translategemma:4b")
            .await
            .unwrap();
        assert_eq!(blocks.len(), 1);
        assert_eq!(blocks[0].html, "<p>olá</p>");
        assert_eq!(blocks[0].kind, "body");
        // A different engine/lang/chapter sees nothing.
        assert!(
            store
                .get_translation_blocks("42", 1, "es", "ollama:translategemma:4b")
                .await
                .unwrap()
                .is_empty()
        );
        assert_eq!(store.count_translation_blocks().await.unwrap(), 1);

        // Upsert replaces the text for the same hash.
        store
            .put_translation_blocks(
                "42",
                1,
                "pt-BR",
                "ollama:translategemma:4b",
                &[NewTranslationBlock {
                    kind: "body",
                    block_hash: &hash,
                    html: "<p>olá de novo</p>",
                }],
            )
            .await
            .unwrap();
        let blocks = store
            .get_translation_blocks("42", 1, "pt-BR", "ollama:translategemma:4b")
            .await
            .unwrap();
        assert_eq!(blocks[0].html, "<p>olá de novo</p>");
        assert_eq!(store.count_translation_blocks().await.unwrap(), 1);

        assert_eq!(
            store
                .delete_translation_blocks("42", 1, "pt-BR", "ollama:translategemma:4b")
                .await
                .unwrap(),
            1
        );
        assert_eq!(store.count_translation_blocks().await.unwrap(), 0);
        assert_eq!(store.delete_all_translations().await.unwrap(), 0);
    }

    #[tokio::test]
    async fn runs_are_recorded_and_pruned() {
        let store = store("runs").await;
        for index in 0..3 {
            store
                .record_translation_run(&NewTranslationRun {
                    work_id: "42",
                    chapter_idx: index,
                    target_lang: "pt-BR",
                    engine: "libretranslate:default",
                    blocks: 4,
                    chars: 1_000,
                    latency_ms: 120,
                    outcome: "done",
                    error: None,
                })
                .await
                .unwrap();
        }
        store
            .record_translation_run(&NewTranslationRun {
                work_id: "42",
                chapter_idx: 9,
                target_lang: "pt-BR",
                engine: "libretranslate:default",
                blocks: 1,
                chars: 10,
                latency_ms: 5,
                outcome: "failed",
                error: Some("HTTP 401: bad key [redacted]"),
            })
            .await
            .unwrap();
        let runs = store.recent_translation_runs(10).await.unwrap();
        assert_eq!(runs.len(), 4);
        assert_eq!(runs[0].chapter_idx, 9, "newest first");
        assert_eq!(runs[0].outcome, "failed");
        assert!(
            runs[0]
                .error
                .as_deref()
                .unwrap_or("")
                .contains("[redacted]")
        );
        assert_eq!(store.recent_translation_runs(0).await.unwrap().len(), 1);
    }
}
