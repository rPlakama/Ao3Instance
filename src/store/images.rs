//! Cached author-embedded images (`migrations/0016_images.sql`).
//!
//! One row per normalized image URL, content-addressed by `sha256(url)`. The
//! bytes are only ever filled by [`crate::images`], which sniffs real image
//! magic bytes; no HTML page can enter this table.

use std::collections::HashSet;

use sqlx::Row;

use super::{CachedImage, Store};
use crate::error::{Error, Result};

impl Store {
    /// Inserts an image unless its URL key is already cached.
    ///
    /// Returns `true` when a new row was written, `false` for a duplicate.
    pub async fn put_image(&self, image: &CachedImage) -> Result<bool> {
        let result = sqlx::query(
            "INSERT OR IGNORE INTO images
               (key, url, content_type, bytes, byte_len, fetched_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        )
        .bind(&image.key)
        .bind(&image.url)
        .bind(&image.content_type)
        .bind(&image.bytes)
        .bind(image.byte_len)
        .bind(image.fetched_at)
        .execute(&self.pool)
        .await
        .map_err(|error| Error::Store(format!("put image: {error}")))?;
        Ok(result.rows_affected() > 0)
    }

    pub async fn get_image(&self, key: &str) -> Result<Option<CachedImage>> {
        let row = sqlx::query(
            "SELECT key, url, content_type, bytes, byte_len, fetched_at
             FROM images WHERE key = ?1",
        )
        .bind(key)
        .fetch_optional(&self.pool)
        .await
        .map_err(|error| Error::Store(format!("get image: {error}")))?;
        Ok(row.map(|row| CachedImage {
            key: row.get("key"),
            url: row.get("url"),
            content_type: row.get("content_type"),
            bytes: row.get("bytes"),
            byte_len: row.get("byte_len"),
            fetched_at: row.get("fetched_at"),
        }))
    }

    /// Which of `keys` are cached. One cheap indexed query per key; callers
    /// pass the handful of images a chapter references, never a whole library.
    pub async fn image_keys_present(&self, keys: &[String]) -> Result<HashSet<String>> {
        let mut present = HashSet::new();
        for key in keys {
            let found: Option<String> = sqlx::query_scalar("SELECT key FROM images WHERE key = ?1")
                .bind(key)
                .fetch_optional(&self.pool)
                .await
                .map_err(|error| Error::Store(format!("image present: {error}")))?;
            if let Some(key) = found {
                present.insert(key);
            }
        }
        Ok(present)
    }

    pub async fn count_images(&self) -> Result<i64> {
        sqlx::query_scalar("SELECT COUNT(*) FROM images")
            .fetch_one(&self.pool)
            .await
            .map_err(|error| Error::Store(format!("count images: {error}")))
    }

    pub async fn total_image_bytes(&self) -> Result<i64> {
        sqlx::query_scalar("SELECT COALESCE(SUM(byte_len), 0) FROM images")
            .fetch_one(&self.pool)
            .await
            .map_err(|error| Error::Store(format!("sum image bytes: {error}")))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db;

    async fn test_store(tag: &str) -> (Store, std::path::PathBuf) {
        let dir = std::env::temp_dir().join(format!("ao3i-images-{}-{tag}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let pool = db::open(&dir.join("test.db")).await.unwrap();
        (Store::new(pool), dir)
    }

    fn image(key: &str) -> CachedImage {
        CachedImage {
            key: key.into(),
            url: format!("https://example.org/{key}.png"),
            content_type: "image/png".into(),
            bytes: b"\x89PNG\r\n\x1a\nfake".to_vec(),
            byte_len: 12,
            fetched_at: 1_700_000_000,
        }
    }

    #[tokio::test]
    async fn images_round_trip_and_ignore_duplicates() {
        let (store, dir) = test_store("roundtrip").await;
        assert!(store.put_image(&image("a")).await.unwrap());
        assert!(
            !store.put_image(&image("a")).await.unwrap(),
            "same URL key is insert-once"
        );
        let stored = store.get_image("a").await.unwrap().expect("stored image");
        assert_eq!(stored.bytes, image("a").bytes);
        assert_eq!(stored.content_type, "image/png");
        assert_eq!(store.count_images().await.unwrap(), 1);
        assert_eq!(store.total_image_bytes().await.unwrap(), 12);
        assert!(store.get_image("missing").await.unwrap().is_none());

        let present = store
            .image_keys_present(&["a".to_string(), "missing".to_string()])
            .await
            .unwrap();
        assert_eq!(present.len(), 1);
        assert!(present.contains("a"));
        drop(std::fs::remove_dir_all(&dir));
    }
}
