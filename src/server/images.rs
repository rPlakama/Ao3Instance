//! Author-embedded image caching: background job, local route and map helpers.
//!
//! Caching a work is one user action; the image follow-up it triggers is
//! deliberately small and serialized:
//!
//! 1. collect the `<img src>` values of that work's cached chapters and notes;
//! 2. fetch only the missing ones, one at a time, spaced like the AO3 client,
//!    through [`crate::images::Fetcher`] (no cookies, public hosts only);
//! 3. re-export the work's EPUB books so they pick up the new images.
//!
//! The job runs after the reader response, so opening a work is never blocked
//! on a third-party image host. `AO3I_IMAGE_CACHE=off` turns the whole path
//! off, and the per-work caps in [`crate::consts`] bound what one page can pull.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Instant;

use axum::{
    extract::{Path, State},
    http::{HeaderValue, header},
    response::{IntoResponse, Response},
};

use super::AppState;
use super::error::{AppError, Handled};
use crate::consts;
use crate::epub::EmbeddedImage;
use crate::error::Result;
use crate::images::image_sources;
use crate::store::{CachedImage, StoredChapter};
use crate::time::now_secs;

/// Serves one cached image byte-for-byte.
pub(super) async fn serve(
    State(state): State<Arc<AppState>>,
    Path(key): Path<String>,
) -> Handled<Response> {
    if !is_cache_key(&key) {
        return Err(AppError::NotFound);
    }
    let Some(image) = state.store.get_image(&key).await? else {
        return Err(AppError::NotFound);
    };
    let content_type = match image.content_type.as_str() {
        "image/png" => "image/png",
        "image/jpeg" => "image/jpeg",
        "image/gif" => "image/gif",
        "image/webp" => "image/webp",
        _ => return Err(AppError::NotFound),
    };
    let mut response = image.bytes.into_response();
    let headers = response.headers_mut();
    headers.insert(header::CONTENT_TYPE, HeaderValue::from_static(content_type));
    headers.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("public, max-age=31536000, immutable"),
    );
    headers.insert(
        axum::http::HeaderName::from_static("x-content-type-options"),
        HeaderValue::from_static("nosniff"),
    );
    headers.insert(
        axum::http::HeaderName::from_static("content-security-policy"),
        HeaderValue::from_static("default-src 'none'"),
    );
    Ok(response)
}

fn is_cache_key(key: &str) -> bool {
    key.len() == 64 && key.bytes().all(|byte| byte.is_ascii_hexdigit())
}

/// Schedules the image follow-up for one just-cached work.
pub(super) fn schedule_work(state: &Arc<AppState>, work_id: &str) {
    if !state.image_cache_enabled {
        return;
    }
    let state = Arc::clone(state);
    let work_id = work_id.to_string();
    tokio::spawn(async move {
        let _guard = state.image_jobs.lock().await;
        match cache_work_images(&state, &work_id).await {
            Ok(summary) if summary.cached > 0 => {
                eprintln!(
                    "images: work {work_id}: cached {} image(s), {} bytes",
                    summary.cached, summary.bytes
                );
                super::library::export_cached_work(&state, &work_id).await;
            }
            Ok(summary) if summary.failed > 0 => {
                eprintln!(
                    "images: work {work_id}: no new image cached ({} failed)",
                    summary.failed
                );
            }
            Ok(_) => {}
            Err(error) => eprintln!("images: work {work_id}: {error}"),
        }
    });
}

/// Backfills images for a set of already-cached works (Export now).
pub(super) fn schedule_backfill(state: &Arc<AppState>, work_ids: Vec<String>) {
    if !state.image_cache_enabled || work_ids.is_empty() {
        return;
    }
    let state = Arc::clone(state);
    tokio::spawn(async move {
        let _guard = state.image_jobs.lock().await;
        for work_id in work_ids {
            match cache_work_images(&state, &work_id).await {
                Ok(summary) if summary.cached > 0 => {
                    eprintln!(
                        "images: work {work_id}: cached {} image(s), {} bytes",
                        summary.cached, summary.bytes
                    );
                    super::library::export_cached_work(&state, &work_id).await;
                }
                Ok(_) => {}
                Err(error) => eprintln!("images: work {work_id}: {error}"),
            }
        }
    });
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
struct CacheSummary {
    cached: usize,
    failed: usize,
    bytes: usize,
}

/// Fetches and stores every missing image referenced by one cached work.
async fn cache_work_images(state: &AppState, work_id: &str) -> Result<CacheSummary> {
    let chapters = state.store.get_chapters(work_id).await?;
    let sources = chapter_image_sources(&chapters, &state.base_url);
    if sources.is_empty() {
        return Ok(CacheSummary::default());
    }

    // One fetch per unique target URL; several raw forms can share a key.
    let mut unique: Vec<(String, String)> = Vec::new();
    let mut seen_keys = HashSet::new();
    for source in &sources {
        if seen_keys.insert(source.key.clone()) {
            unique.push((source.key.clone(), source.resolved.clone()));
        }
    }
    let keys: Vec<String> = unique.iter().map(|(key, _)| key.clone()).collect();
    let present = state.store.image_keys_present(&keys).await?;
    let missing: Vec<&(String, String)> = unique
        .iter()
        .filter(|(key, _)| !present.contains(key))
        .collect();
    if missing.is_empty() {
        return Ok(CacheSummary::default());
    }

    let referer = format!("{}/works/{work_id}", state.base_url.trim_end_matches('/'));
    let mut summary = CacheSummary::default();
    let mut last_request: Option<Instant> = None;
    for (key, resolved) in missing {
        if summary.cached >= consts::IMAGE_MAX_PER_WORK {
            eprintln!("images: work {work_id}: per-work image cap reached");
            break;
        }
        if let Some(last) = last_request {
            let wait = state.image_spacing.saturating_sub(last.elapsed());
            if !wait.is_zero() {
                tokio::time::sleep(wait).await;
            }
        }
        let fetched = state.image_fetcher.fetch(resolved, &referer).await;
        last_request = Some(Instant::now());
        match fetched {
            Ok(image) => {
                if summary.bytes + image.bytes.len() > consts::IMAGE_MAX_TOTAL_BYTES_PER_WORK {
                    eprintln!("images: work {work_id}: per-work byte cap reached");
                    break;
                }
                let byte_len = i64::try_from(image.bytes.len()).unwrap_or(i64::MAX);
                let record = CachedImage {
                    key: key.clone(),
                    url: resolved.clone(),
                    content_type: image.content_type.to_string(),
                    byte_len,
                    bytes: image.bytes,
                    fetched_at: now_secs(),
                };
                let byte_len = record.bytes.len();
                if state.store.put_image(&record).await? {
                    summary.cached += 1;
                    summary.bytes += byte_len;
                }
            }
            Err(error) => {
                summary.failed += 1;
                // Log the cache key rather than the URL: keys are hashes, so a
                // query string or token in an image URL never reaches stderr.
                eprintln!("images: work {work_id}: {key}: {error}");
            }
        }
    }
    Ok(summary)
}

/// Extracts and de-duplicates the image references of a set of chapters.
pub(super) fn chapter_image_sources(
    chapters: &[StoredChapter],
    base_url: &str,
) -> Vec<crate::images::ImageSource> {
    let mut sources = Vec::new();
    let mut seen = HashSet::new();
    for chapter in chapters {
        for html in [
            Some(chapter.body_html.as_str()),
            chapter.notes_html.as_deref(),
        ]
        .into_iter()
        .flatten()
        {
            for source in image_sources(html, base_url) {
                if seen.insert(source.raw.clone()) {
                    sources.push(source);
                }
            }
        }
    }
    sources
}

/// `raw URL → /images/<key>` for the chapter HTML the reader is rendering.
///
/// OCR does not exist here; this simply points cached `<img>` elements at the
/// local route. Uncached images keep their remote URL, exactly as before.
pub(super) async fn reader_map(
    state: &AppState,
    chapters: &[StoredChapter],
) -> Result<HashMap<String, String>> {
    let sources = chapter_image_sources(chapters, &state.base_url);
    if sources.is_empty() {
        return Ok(HashMap::new());
    }
    let keys: Vec<String> = sources.iter().map(|source| source.key.clone()).collect();
    let present = state.store.image_keys_present(&keys).await?;
    let mut map = HashMap::new();
    for source in sources {
        if present.contains(&source.key) {
            map.insert(source.raw, format!("/images/{}", source.key));
        }
    }
    Ok(map)
}

/// `raw URL → EmbeddedImage` for the EPUB packager.
pub(super) async fn embedded_map(
    state: &AppState,
    chapters: &[StoredChapter],
) -> Result<HashMap<String, EmbeddedImage>> {
    let sources = chapter_image_sources(chapters, &state.base_url);
    if sources.is_empty() {
        return Ok(HashMap::new());
    }
    let keys: Vec<String> = sources.iter().map(|source| source.key.clone()).collect();
    let present = state.store.image_keys_present(&keys).await?;
    let mut images: HashMap<String, EmbeddedImage> = HashMap::new();
    for key in present {
        let Some(image) = state.store.get_image(&key).await? else {
            continue;
        };
        images.insert(
            key,
            EmbeddedImage {
                key: image.key,
                media_type: image.content_type,
                bytes: image.bytes,
            },
        );
    }
    let mut map = HashMap::new();
    for source in sources {
        if let Some(image) = images.get(&source.key) {
            map.insert(source.raw, image.clone());
        }
    }
    Ok(map)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cache_keys_are_sha256_hex_only() {
        let key = crate::store::sha256_hex(b"https://example.org/x.png");
        assert!(is_cache_key(&key));
        assert!(!is_cache_key("short"));
        assert!(!is_cache_key(&"z".repeat(64)));
    }
}
