//! Library preferences and EPUB export handlers.
//!
//! The preference is local (SQLite `settings`), so no upstream request is ever
//! involved. Export failures are logged and never fail the read that cached the
//! work: a broken library folder must not make the reader unavailable.

use std::sync::Arc;

use axum::{
    extract::{Form, Query, State},
    response::{Html, Redirect},
};
use serde::Deserialize;

use super::AppState;
use super::error::{AppError, Handled};
use crate::ao3::parse::{SpaceMode, percent_encode};
use crate::epub::{self, Preferences};
use crate::render::{self, NavSection};

#[derive(Deserialize)]
pub(super) struct LibraryQuery {
    ok: Option<String>,
    error: Option<String>,
}

pub(super) async fn prefs(
    State(state): State<Arc<AppState>>,
    Query(query): Query<LibraryQuery>,
) -> Handled<Html<String>> {
    let preferences = state.epub.read().await.clone();
    let cached_works = state.store.count_works().await?;
    let cached_images = state.store.count_images().await?;
    let image_bytes = state.store.total_image_bytes().await?;
    let page = super::page_context(&state, "Library — AO3Instance", NavSection::Session).await;
    Ok(Html(render::library_page(
        &page,
        preferences.enabled,
        &preferences.root,
        cached_works,
        state.image_cache_enabled,
        cached_images,
        image_bytes,
        query.ok.as_deref(),
        query.error.as_deref(),
    )))
}

#[derive(Deserialize)]
pub(super) struct PreferencesForm {
    path: String,
    enabled: Option<String>,
}

pub(super) async fn save(
    State(state): State<Arc<AppState>>,
    Form(form): Form<PreferencesForm>,
) -> Handled<Redirect> {
    let default_root = epub::default_root(&state.data_dir);
    let root = match epub::resolve_root(&form.path, &default_root) {
        Ok(root) => root,
        Err(error) => return Ok(redirect("error", &error.to_string())),
    };
    if let Err(error) = epub::prepare_root(&root) {
        return Ok(redirect("error", &error.to_string()));
    }
    let preferences = Preferences {
        enabled: form.enabled.is_some(),
        root,
    };
    preferences.save(&state.store).await?;
    *state.epub.write().await = preferences.clone();
    Ok(redirect(
        "ok",
        if preferences.enabled {
            "Library settings saved. Cached works are now written as EPUBs."
        } else {
            "Library settings saved. Automatic EPUB export is off."
        },
    ))
}

/// Explicit backfill for works cached before the preference was enabled.
pub(super) async fn export_all(State(state): State<Arc<AppState>>) -> Handled<Redirect> {
    let preferences = state.epub.read().await.clone();
    if !preferences.enabled {
        return Ok(redirect(
            "error",
            "Enable \"Save cached works as epubs\" and save the library settings first.",
        ));
    }
    let works = state.store.all_works().await?;
    if works.is_empty() {
        return Ok(redirect("error", "No cached works to export yet."));
    }
    let mut payload = Vec::with_capacity(works.len());
    let mut work_ids = Vec::with_capacity(works.len());
    for work in works {
        let chapters = state.store.get_chapters(&work.ao3_id).await?;
        let images = match super::images::embedded_map(&state, &chapters).await {
            Ok(images) => images,
            Err(error) => {
                eprintln!("epub: work {}: image map failed: {error}", work.ao3_id);
                std::collections::HashMap::new()
            }
        };
        work_ids.push(work.ao3_id.clone());
        payload.push((work, chapters, images));
    }
    let root = preferences.root.clone();
    let root_display = root.display().to_string();
    let export = tokio::task::spawn_blocking(move || {
        let mut files = 0usize;
        let mut failed = Vec::new();
        for (work, chapters, images) in &payload {
            match epub::export_work(&root, work, chapters, images) {
                Ok(report) => files += report.chapter_files,
                Err(error) => failed.push(format!("work {}: {error}", work.ao3_id)),
            }
        }
        (payload.len(), files, failed)
    })
    .await
    .map_err(|error| AppError::Internal(format!("EPUB export task failed: {error}")))?;

    let (works, files, failed) = export;
    // Fill in any images that were not cached yet; each work is re-exported
    // once its image cache is up to date.
    super::images::schedule_backfill(&state, work_ids);
    if failed.is_empty() {
        Ok(redirect(
            "ok",
            &format!(
                "Exported {works} works ({files} chapter EPUBs) to {root_display}. \
                 Missing images are being cached in the background."
            ),
        ))
    } else {
        Ok(redirect(
            "error",
            &format!(
                "Exported {files} chapter EPUBs from {} works, but {} failed: {}",
                works - failed.len().min(works),
                failed.len(),
                failed.join("; "),
            ),
        ))
    }
}

/// Exports one just-cached work when the preference is on.
///
/// Best-effort by design: the cache write already succeeded, so a library
/// failure is logged instead of turning a readable work into an error page.
pub(super) async fn export_cached_work(state: &AppState, work_id: &str) {
    let preferences = state.epub.read().await.clone();
    if !preferences.enabled {
        return;
    }
    let work = match state.store.get_work(work_id).await {
        Ok(Some(work)) => work,
        Ok(None) => return,
        Err(error) => {
            eprintln!("epub: work {work_id}: {error}");
            return;
        }
    };
    let chapters = match state.store.get_chapters(work_id).await {
        Ok(chapters) => chapters,
        Err(error) => {
            eprintln!("epub: work {work_id}: {error}");
            return;
        }
    };
    let images = match super::images::embedded_map(state, &chapters).await {
        Ok(images) => images,
        Err(error) => {
            eprintln!("epub: work {work_id}: image map failed: {error}");
            std::collections::HashMap::new()
        }
    };
    let root = preferences.root;
    let id = work.ao3_id.clone();
    match tokio::task::spawn_blocking(move || epub::export_work(&root, &work, &chapters, &images))
        .await
    {
        Ok(Ok(report)) => eprintln!(
            "epub: work {id} -> {} ({} chapter files)",
            report.work_dir.display(),
            report.chapter_files
        ),
        Ok(Err(error)) => eprintln!("epub: work {id}: {error}"),
        Err(error) => eprintln!("epub: work {id}: export task failed: {error}"),
    }
}

fn redirect(kind: &str, message: &str) -> Redirect {
    Redirect::to(&format!(
        "/session/library?{kind}={}",
        percent_encode(message, SpaceMode::Percent20)
    ))
}
