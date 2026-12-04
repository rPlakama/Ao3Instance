//! Translation preferences, job start/progress/cancel handlers.
//!
//! Starting a translation is an explicit POST with an in-memory job and a
//! progress page; nothing is fetched or translated by a GET. The API key never
//! leaves the encrypted settings row except to build one provider request, and
//! provider errors are redacted before they reach HTML or SQLite.

use std::sync::Arc;
use std::sync::atomic::Ordering;

use axum::{
    extract::{Form, Path, Query, State},
    response::{Html, IntoResponse, Redirect, Response},
};
use serde::Deserialize;

use super::AppState;
use super::error::{AppError, Handled};
use super::writes::notice_text;
use crate::ao3::parse::{SpaceMode, percent_encode};
use crate::crypto::SecretString;
use crate::error::Error;
use crate::render::{self, NavSection};
use crate::time::now_secs;
use crate::translate::config::parse_glossary;
use crate::translate::jobs::{JobState, TranslationJob};
use crate::translate::languages;
use crate::translate::presets;
use crate::translate::{self, ChapterSource, TranslationConfig};

#[derive(Deserialize)]
pub(super) struct PrefsQuery {
    ok: Option<String>,
    error: Option<String>,
}

pub(super) async fn prefs(
    State(state): State<Arc<AppState>>,
    Query(query): Query<PrefsQuery>,
) -> Handled<Html<String>> {
    let page = super::page_context(&state, "Translation — AO3Instance", NavSection::Session).await;
    let config = state.translation.read().await.clone();
    let runs = state.store.recent_translation_runs(5).await?;
    let blocks_cached = state.store.count_translation_blocks().await?;
    let view = render::TranslationPrefsView {
        allowed: state.translation_allowed,
        config: config.as_ref(),
        languages: languages::LANGUAGES,
        presets: presets::PRESETS,
        blocks_cached,
        runs: &runs,
        notice: query.ok.as_deref(),
        error: query.error.as_deref(),
    };
    Ok(Html(render::translation_prefs_page(&page, &view)))
}

#[derive(Deserialize)]
pub(super) struct PrefsForm {
    enabled: Option<String>,
    target: String,
    preset: String,
    endpoint: Option<String>,
    model: Option<String>,
    api_key: Option<String>,
    clear_key: Option<String>,
    chunk_chars: Option<String>,
    notes: Option<String>,
    auto_show: Option<String>,
    glossary: Option<String>,
    consent: Option<String>,
    test: Option<String>,
}

pub(super) async fn save(
    State(state): State<Arc<AppState>>,
    Form(form): Form<PrefsForm>,
) -> Handled<Redirect> {
    if !state.translation_allowed {
        return Ok(redirect_prefs(
            "error",
            "Translation is disabled by the operator (AO3I_TRANSLATION=off).",
        ));
    }
    let old = state.translation.read().await.clone();
    let mut next = (*old).clone();

    let Some(target) = languages::by_code(&form.target) else {
        return Ok(redirect_prefs(
            "error",
            "Choose a target language from the list.",
        ));
    };
    next.target = target;
    let Some(preset) = presets::lookup(&form.preset) else {
        return Ok(redirect_prefs(
            "error",
            "Unknown translation engine preset.",
        ));
    };
    next.preset = preset;
    next.enabled = form.enabled.is_some();

    let endpoint = form.endpoint.as_deref().unwrap_or("").trim();
    next.endpoint_override =
        if endpoint.is_empty() || endpoint.trim_end_matches('/') == preset.endpoint {
            String::new()
        } else {
            endpoint.to_string()
        };
    next.model = form.model.as_deref().unwrap_or("").trim().to_string();

    let new_key = form
        .api_key
        .as_deref()
        .map(str::trim)
        .filter(|key| !key.is_empty());
    let provider_changed =
        preset.id != old.preset.id || next.endpoint_host() != old.endpoint_host();
    if form.clear_key.is_some() {
        next.api_key = None;
    } else if let Some(key) = new_key {
        if key.chars().count() > 512 || key.chars().any(char::is_control) {
            return Ok(redirect_prefs(
                "error",
                "The API key contains invalid characters or is too long.",
            ));
        }
        next.api_key = Some(SecretString::new(key.to_string()));
    } else if provider_changed {
        // Never forward one provider's key to another preset or host: a blank
        // field after switching means "no key yet", not "reuse the old secret".
        next.api_key = None;
    }

    let fallback_chunk = preset.family.default_chunk_chars();
    next.chunk_chars = match form
        .chunk_chars
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        Some(value) => match value.parse::<usize>() {
            Ok(chunk) => chunk,
            Err(_) => {
                return Ok(redirect_prefs(
                    "error",
                    "Text per request must be a whole number of characters.",
                ));
            }
        },
        None => fallback_chunk,
    };
    next.translate_notes = form.notes.is_some();
    next.auto_show = form.auto_show.is_some();
    next.glossary = parse_glossary(form.glossary.as_deref().unwrap_or(""));

    if form.consent.is_some() {
        next.record_consent();
    }

    let validation = if next.enabled {
        next.validate_usable(state.translation_allow_remote)
    } else {
        next.validate_shape(state.translation_allow_remote)
    };
    if let Err(error) = validation {
        return Ok(redirect_prefs("error", &error.to_string()));
    }
    if next.enabled && next.consent_missing() {
        return Ok(redirect_prefs(
            "error",
            "Confirm that chapter text may be sent to the configured inference provider.",
        ));
    }

    if let Err(error) = next.save(&state.store, &state.key).await {
        return Err(AppError::from(error));
    }
    *state.translation.write().await = Arc::new(next.clone());

    if form.test.is_some() {
        if !next.enabled {
            return Ok(redirect_prefs(
                "error",
                "Enable translation before testing it.",
            ));
        }
        return match translate::probe(&next, state.translation_allow_remote).await {
            Ok((text, latency_ms)) => Ok(redirect_prefs(
                "ok",
                &format!("Test OK in {latency_ms} ms — “{}”", truncate(&text, 120)),
            )),
            Err(error) => Ok(redirect_prefs("error", &redact_message(&next, &error))),
        };
    }
    Ok(redirect_prefs("ok", "Translation settings saved."))
}

pub(super) async fn clear(State(state): State<Arc<AppState>>) -> Handled<Redirect> {
    let removed = state.store.delete_all_translations().await?;
    Ok(redirect_prefs(
        "ok",
        &format!("Cleared {removed} cached translation block(s)."),
    ))
}

#[derive(Deserialize)]
pub(super) struct StartForm {
    chapter: i64,
    lang: Option<String>,
}

pub(super) async fn start(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Form(form): Form<StartForm>,
) -> Handled<Redirect> {
    if !state.translation_allowed {
        return Ok(Redirect::to(&format!(
            "/session/translation?error={}",
            percent_encode(
                "Translation is disabled by the operator (AO3I_TRANSLATION=off).",
                SpaceMode::Percent20
            )
        )));
    }
    let old = state.translation.read().await.clone();
    if let Err(error) = old.validate_usable(state.translation_allow_remote) {
        return Ok(redirect_prefs("error", &error.to_string()));
    }
    let mut config = (*old).clone();
    if let Some(code) = form
        .lang
        .as_deref()
        .map(str::trim)
        .filter(|c| !c.is_empty())
    {
        let Some(target) = languages::by_code(code) else {
            return Err(AppError::BadRequest(format!(
                "Unknown translation language {code:?}."
            )));
        };
        config.target = target;
    }

    let work = state.store.get_work(&id).await?.ok_or(AppError::NotFound)?;
    let chapters = state.store.get_chapters(&id).await?;
    let chapter = chapters
        .iter()
        .find(|chapter| chapter.idx == form.chapter)
        .ok_or(AppError::NotFound)?;

    if let Some(declared) = work.language.as_deref()
        && config.target.matches_declared(declared)
    {
        return Ok(Redirect::to(&format!(
            "/read/{id}?chapter={}&notice=translation_same_language",
            form.chapter
        )));
    }

    let source = ChapterSource {
        declared_language: work.language.clone(),
        title: chapter.title.clone(),
        body_html: render::sanitize(&chapter.body_html),
        notes_html: chapter
            .notes_html
            .as_deref()
            .filter(|notes| !notes.trim().is_empty())
            .map(render::sanitize),
    };
    let cached = state
        .store
        .get_translation_blocks(&id, form.chapter, config.target.bcp47, &config.engine_key())
        .await?;
    let plan = translate::plan(&source, config.translate_notes, &cached)
        .map_err(|error| AppError::BadRequest(error.to_string()))?;
    if plan.complete() {
        return Ok(reader_redirect(
            &id,
            form.chapter,
            config.target.bcp47,
            None,
        ));
    }

    let engine = translate::Engine::build(&config, state.translation_allow_remote)
        .map_err(|error| AppError::BadRequest(error.to_string()))?;
    let job = Arc::new(TranslationJob::new(
        new_job_id(),
        id.clone(),
        form.chapter,
        config.target.bcp47,
        engine.label(),
        config.engine_key(),
    ));
    {
        let mut jobs = state.translation_jobs.lock().await;
        if let Err(active) = jobs.start(Arc::clone(&job)) {
            return Ok(Redirect::to(&format!("/translate/{}?busy=1", active.id)));
        }
    }

    let planned_chars = plan.missing_chars();
    let config = Arc::new(config);
    let bg_state = Arc::clone(&state);
    let bg_job = Arc::clone(&job);
    tokio::spawn(async move {
        let result =
            translate::run_job(&bg_state.store, &engine, &config, &source, &plan, &bg_job).await;
        let (terminal, outcome, error) = match result {
            Ok(translate::JobEnd::Done) => (JobState::Done, "done", None),
            Ok(translate::JobEnd::Cancelled) => (JobState::Cancelled, "cancelled", None),
            Err(error) => {
                let message = redact_message(&config, &error);
                (JobState::Failed(message.clone()), "failed", Some(message))
            }
        };
        let blocks = bg_job.done.load(Ordering::SeqCst);
        if let Err(error) = translate::record_run(
            &bg_state.store,
            &bg_job,
            &config,
            blocks,
            planned_chars,
            outcome,
            error.as_deref(),
        )
        .await
        {
            eprintln!("record translation run: {error}");
        }
        bg_job.set_state(terminal);
        bg_state.translation_jobs.lock().await.finish(&bg_job.id);
    });

    Ok(Redirect::to(&format!("/translate/{}", job.id)))
}

#[derive(Deserialize)]
pub(super) struct JobQuery {
    busy: Option<String>,
}

pub(super) async fn job(
    State(state): State<Arc<AppState>>,
    Path(job_id): Path<String>,
    Query(query): Query<JobQuery>,
) -> Handled<Response> {
    let found = state.translation_jobs.lock().await.find(&job_id);
    let Some(job) = found else {
        return Ok(Html(render::error_page(
            404,
            "This translation job is no longer running (the server may have restarted). \
             Start the translation again from the chapter.",
        ))
        .into_response());
    };
    let snapshot = job.snapshot();
    if matches!(snapshot.state, JobState::Done) {
        return Ok(reader_redirect(
            &snapshot.work_id,
            snapshot.chapter_idx,
            &snapshot.target_lang,
            Some("translation_done"),
        )
        .into_response());
    }
    let running = snapshot.state.is_running();
    let mut page =
        super::page_context(&state, "Translation — AO3Instance", NavSection::Session).await;
    if running {
        page = page.with_refresh(2);
    }
    Ok(Html(render::translation_job_page(
        &page,
        &snapshot,
        query.busy.is_some(),
    ))
    .into_response())
}

pub(super) async fn cancel(
    State(state): State<Arc<AppState>>,
    Path(job_id): Path<String>,
) -> Handled<Redirect> {
    if !state.translation_jobs.lock().await.cancel(&job_id) {
        return Ok(redirect_prefs(
            "error",
            "This translation job is no longer running; start again from the chapter.",
        ));
    }
    Ok(Redirect::to(&format!("/translate/{job_id}")))
}

fn reader_redirect(work_id: &str, chapter: i64, lang: &str, notice: Option<&str>) -> Redirect {
    // The reader resolves `notice` through its known-key table, so the URL
    // carries the key (`translation_done`), never the rendered sentence.
    let notice = notice
        .filter(|key| notice_text(key).is_some())
        .map(|key| format!("&notice={}", percent_encode(key, SpaceMode::Percent20)))
        .unwrap_or_default();
    Redirect::to(&format!(
        "/read/{work_id}?chapter={chapter}&lang={}{notice}",
        percent_encode(lang, SpaceMode::Percent20),
    ))
}

fn redirect_prefs(kind: &str, message: &str) -> Redirect {
    Redirect::to(&format!(
        "/session/translation?{kind}={}",
        percent_encode(message, SpaceMode::Percent20)
    ))
}

fn redact_message(config: &TranslationConfig, error: &Error) -> String {
    crate::translate::engine::redact(&error.to_string(), config.api_key.as_ref())
}

fn truncate(text: &str, max: usize) -> String {
    let text = text.trim();
    if text.chars().count() <= max {
        return text.to_string();
    }
    let mut out: String = text.chars().take(max).collect();
    out.push('…');
    out
}

fn new_job_id() -> String {
    let mut bytes = [0u8; 8];
    if openssl::rand::rand_bytes(&mut bytes).is_err() {
        return format!("{:x}", now_secs());
    }
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

// Keep the module-level imports used by tests and future handlers honest.
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redirects_preserve_known_notices_only() {
        let redirect = reader_redirect("42", 3, "pt-BR", Some("translation_done"));
        let location = format!("{:?}", redirect);
        assert!(
            location.contains("/read/42?chapter=3&lang=pt-BR"),
            "{location}"
        );
        let unknown = reader_redirect("42", 3, "pt-BR", Some("nonsense"));
        assert!(
            !format!("{unknown:?}").contains("notice"),
            "unknown keys ignored"
        );
    }

    #[test]
    fn job_ids_are_random_hex() {
        let first = new_job_id();
        let second = new_job_id();
        assert_eq!(first.len(), 16, "{first}");
        assert!(first.chars().all(|ch| ch.is_ascii_hexdigit()));
        assert_ne!(first, second);
    }

    #[test]
    fn glossary_helpers_match_the_form() {
        use crate::translate::config::format_glossary;
        assert_eq!(format_glossary(&parse_glossary("A => B")), "A => B");
    }

    #[test]
    fn config_defaults_are_disabled() {
        let defaults = crate::translate::TranslationConfig::defaults();
        assert!(!defaults.enabled);
    }
}
