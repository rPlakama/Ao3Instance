//! Translation preferences, job start/progress/cancel handlers.
//!
//! Starting a translation is an explicit POST with an in-memory job and a
//! progress page; nothing is fetched or translated by a GET. The API key never
//! leaves the encrypted settings row except to build one provider request, and
//! provider errors are redacted before they reach HTML or SQLite.

use std::sync::Arc;
use std::sync::atomic::Ordering;

use axum::{
    Json,
    extract::{Form, Path, Query, State},
    http::{HeaderMap, header},
    response::{Html, IntoResponse, Redirect, Response},
};
use serde::Deserialize;
use serde_json::json;

use super::AppState;
use super::error::{AppError, Handled};
use super::writes::notice_text;
use crate::ao3::parse::{SpaceMode, percent_encode};
use crate::crypto::SecretString;
use crate::error::Error;
use crate::render::{self, NavSection};
use crate::time::now_secs;
use crate::translate::config::parse_glossary;
use crate::translate::jobs::{JobScope, JobState, JobStatus, TranslationJob};
use crate::translate::languages;
use crate::translate::presets;
use crate::translate::{self, ChapterSource, ChapterWork, TranslationConfig};

pub(super) async fn redirect_to_prefs() -> Redirect {
    Redirect::to("/session/translation")
}

#[derive(Deserialize)]
pub(super) struct PrefsQuery {
    ok: Option<String>,
    error: Option<String>,
}

async fn snapshot_jobs(state: &AppState) -> (Option<JobStatus>, Vec<JobStatus>) {
    let jobs = state.translation_jobs.lock().await;
    let active = jobs.active().map(|job| job.snapshot());
    let recent = jobs
        .recent()
        .into_iter()
        .take(5)
        .map(|job| job.snapshot())
        .collect();
    (active, recent)
}

fn job_to_json(status: &JobStatus) -> serde_json::Value {
    let target_name = languages::by_code(&status.target_lang)
        .map(|language| language.english.to_string())
        .unwrap_or_else(|| status.target_lang.clone());
    json!({
        "id": status.id,
        "work_id": status.work_id,
        "chapter_idx": status.chapter_idx,
        "scope": status.scope.key(),
        "target_lang": status.target_lang,
        "target_name": target_name,
        "engine_label": status.engine_label,
        "workers": status.workers,
        "total": status.total,
        "done": status.done,
        "percent": status.percent(),
        "chapters_total": status.chapters_total,
        "chapters_done": status.chapters_done,
        "state": status.state.key(),
        "error": status.state.error(),
        "started_at": status.started_at,
    })
}

pub(super) async fn jobs_json(State(state): State<Arc<AppState>>) -> Json<serde_json::Value> {
    let (active, recent) = snapshot_jobs(&state).await;
    Json(json!({
        "active": active.as_ref().map(job_to_json),
        "recent": recent.iter().map(job_to_json).collect::<Vec<_>>(),
    }))
}

pub(super) async fn prefs(
    State(state): State<Arc<AppState>>,
    Query(query): Query<PrefsQuery>,
) -> Handled<Html<String>> {
    let page = super::page_context(&state, "Translation — AO3Instance", NavSection::Session).await;
    let config = state.translation.read().await.clone();
    let runs = state.store.recent_translation_runs(5).await?;
    let blocks_cached = state.store.count_translation_blocks().await?;
    let (active_job, recent_jobs) = snapshot_jobs(&state).await;
    let view = render::TranslationPrefsView {
        allowed: state.translation_allowed,
        config: config.as_ref(),
        languages: languages::LANGUAGES,
        presets: presets::PRESETS,
        discovered_models: &[],
        active_job: active_job.as_ref(),
        recent_jobs: &recent_jobs,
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
    workers: Option<String>,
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

    let provider_changed =
        preset.id != old.preset.id || next.endpoint_host() != old.endpoint_host();
    match resolve_api_key(
        form.api_key.as_deref(),
        form.clear_key.is_some(),
        provider_changed,
        old.api_key.as_ref(),
    ) {
        Ok(key) => next.api_key = key,
        Err(message) => return Ok(redirect_prefs("error", message)),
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
    next.workers = match form
        .workers
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        Some(value) => match value.parse::<usize>() {
            Ok(workers) => workers,
            Err(_) => {
                return Ok(redirect_prefs("error", "Workers must be a whole number."));
            }
        },
        None => old.workers,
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
pub(super) struct ModelsForm {
    preset: String,
    enabled: Option<String>,
    target: Option<String>,
    endpoint: Option<String>,
    model: Option<String>,
    api_key: Option<String>,
    clear_key: Option<String>,
    chunk_chars: Option<String>,
    workers: Option<String>,
    notes: Option<String>,
    auto_show: Option<String>,
    glossary: Option<String>,
    consent: Option<String>,
}

pub(super) async fn models(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Form(form): Form<ModelsForm>,
) -> Handled<Response> {
    let wants_json = headers
        .get(header::ACCEPT)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| value.contains("application/json"));

    if !state.translation_allowed {
        let message = "Translation is disabled by the operator (AO3I_TRANSLATION=off).";
        if wants_json {
            return Ok(Json(json!({"ok": false, "error": message})).into_response());
        }
        return Ok(redirect_prefs("error", message).into_response());
    }

    let Some(preset) = presets::lookup(&form.preset) else {
        let message = "Unknown translation provider.";
        if wants_json {
            return Ok(Json(json!({"ok": false, "error": message})).into_response());
        }
        return Ok(redirect_prefs("error", message).into_response());
    };

    let old = state.translation.read().await.clone();
    let endpoint_input = form.endpoint.as_deref().unwrap_or("").trim();
    let endpoint_override =
        if endpoint_input.is_empty() || endpoint_input.trim_end_matches('/') == preset.endpoint {
            String::new()
        } else {
            endpoint_input.to_string()
        };
    let effective_endpoint = if endpoint_override.is_empty() {
        preset.endpoint
    } else {
        endpoint_override.as_str()
    };
    let provider_changed = preset.id != old.preset.id
        || translate::config::host_of(effective_endpoint) != old.endpoint_host();
    let api_key = match resolve_api_key(
        form.api_key.as_deref(),
        form.clear_key.is_some(),
        provider_changed,
        old.api_key.as_ref(),
    ) {
        Ok(key) => key,
        Err(message) => {
            if wants_json {
                return Ok(Json(json!({"ok": false, "error": message})).into_response());
            }
            return Ok(redirect_prefs("error", message).into_response());
        }
    };

    let result = translate::discover_models(
        preset,
        effective_endpoint,
        api_key.as_ref(),
        state.translation_allow_remote,
    )
    .await;

    if wants_json {
        return Ok(match result {
            Ok(discovery) => Json(json!({
                "ok": true,
                "models": discovery.models,
                "message": discovery.message,
            }))
            .into_response(),
            Err(error) => Json(json!({
                "ok": false,
                "error": crate::translate::engine::redact(&error.to_string(), api_key.as_ref()),
            }))
            .into_response(),
        });
    }

    // No-JS fallback: keep the submitted draft in the form without persisting it yet.
    let mut draft = (*old).clone();
    draft.enabled = form.enabled.is_some();
    if let Some(code) = form.target.as_deref().and_then(languages::by_code) {
        draft.target = code;
    }
    draft.preset = preset;
    draft.endpoint_override = endpoint_override;
    draft.model = form.model.as_deref().unwrap_or("").trim().to_string();
    draft.api_key = api_key;
    if let Some(chunk) = form
        .chunk_chars
        .as_deref()
        .map(str::trim)
        .and_then(|value| value.parse::<usize>().ok())
    {
        draft.chunk_chars = chunk;
    } else {
        draft.chunk_chars = preset.family.default_chunk_chars();
    }
    if let Some(workers) = form
        .workers
        .as_deref()
        .map(str::trim)
        .and_then(|value| value.parse::<usize>().ok())
    {
        draft.workers = workers;
    }
    draft.translate_notes = form.notes.is_some();
    draft.auto_show = form.auto_show.is_some();
    if let Some(glossary) = form.glossary.as_deref() {
        draft.glossary = parse_glossary(glossary);
    }
    if form.consent.is_some() {
        draft.record_consent();
    }

    let (discovered_models, notice, error) = match result {
        Ok(discovery) => (discovery.models, Some(discovery.message), None),
        Err(err) => (Vec::new(), None, Some(redact_message(&draft, &err))),
    };
    let page = super::page_context(&state, "Translation — AO3Instance", NavSection::Session).await;
    let runs = state.store.recent_translation_runs(5).await?;
    let blocks_cached = state.store.count_translation_blocks().await?;
    let (active_job, recent_jobs) = snapshot_jobs(&state).await;
    let view = render::TranslationPrefsView {
        allowed: state.translation_allowed,
        config: &draft,
        languages: languages::LANGUAGES,
        presets: presets::PRESETS,
        discovered_models: &discovered_models,
        active_job: active_job.as_ref(),
        recent_jobs: &recent_jobs,
        blocks_cached,
        runs: &runs,
        notice: notice.as_deref(),
        error: error.as_deref(),
    };
    Ok(Html(render::translation_prefs_page(&page, &view)).into_response())
}

fn resolve_api_key(
    raw: Option<&str>,
    clear_key: bool,
    provider_changed: bool,
    old_key: Option<&SecretString>,
) -> std::result::Result<Option<SecretString>, &'static str> {
    if clear_key {
        return Ok(None);
    }
    if let Some(key) = raw.map(str::trim).filter(|key| !key.is_empty()) {
        if key.chars().count() > 512 || key.chars().any(char::is_control) {
            return Err("The API key contains invalid characters or is too long.");
        }
        return Ok(Some(SecretString::new(key.to_string())));
    }
    if provider_changed {
        // Never forward one provider's key to another preset or host: a blank
        // field after switching means "no key yet", not "reuse the old secret".
        return Ok(None);
    }
    Ok(old_key.cloned())
}

#[derive(Deserialize)]
pub(super) struct StartForm {
    chapter: i64,
    lang: Option<String>,
    scope: Option<String>,
    view_full_work: Option<String>,
}

fn chapter_source(
    declared_language: &Option<String>,
    chapter: &crate::store::StoredChapter,
) -> ChapterSource {
    ChapterSource {
        declared_language: declared_language.clone(),
        title: chapter.title.clone(),
        body_html: render::sanitize(&chapter.body_html),
        notes_html: chapter
            .notes_html
            .as_deref()
            .filter(|notes| !notes.trim().is_empty())
            .map(render::sanitize),
    }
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
    let current_chapter = chapters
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

    let scope = match form.scope.as_deref().map(str::trim) {
        Some("work") => JobScope::Work,
        _ => JobScope::Chapter,
    };
    let full_work = form.view_full_work.is_some();

    enum WorkPayload {
        Chapter {
            source: ChapterSource,
            plan: Box<translate::TranslationPlan>,
        },
        Work {
            chapters: Vec<ChapterWork>,
        },
    }

    let (payload, planned_chars) = match scope {
        JobScope::Chapter => {
            let source = chapter_source(&work.language, current_chapter);
            let cached = state
                .store
                .get_translation_blocks(
                    &id,
                    form.chapter,
                    config.target.bcp47,
                    &config.engine_key(),
                )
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
            let chars = plan.missing_chars();
            (
                WorkPayload::Chapter {
                    source,
                    plan: Box::new(plan),
                },
                chars,
            )
        }
        JobScope::Work => {
            let mut queued = Vec::new();
            let mut had_complete = false;
            let mut total_chars = 0usize;
            for chapter in &chapters {
                let source = chapter_source(&work.language, chapter);
                let cached = state
                    .store
                    .get_translation_blocks(
                        &id,
                        chapter.idx,
                        config.target.bcp47,
                        &config.engine_key(),
                    )
                    .await?;
                let plan = match translate::plan(&source, config.translate_notes, &cached) {
                    Ok(plan) => plan,
                    Err(error) => {
                        if chapters.len() == 1 {
                            return Err(AppError::BadRequest(error.to_string()));
                        }
                        continue;
                    }
                };
                if plan.complete() {
                    had_complete = true;
                    continue;
                }
                total_chars = total_chars.saturating_add(plan.missing_chars());
                queued.push(ChapterWork {
                    chapter_idx: chapter.idx,
                    source,
                    plan,
                });
            }
            if queued.is_empty() {
                if had_complete {
                    return Ok(reader_redirect(
                        &id,
                        form.chapter,
                        config.target.bcp47,
                        None,
                    ));
                }
                return Err(AppError::BadRequest(
                    "this work has no text to translate".into(),
                ));
            }
            (WorkPayload::Work { chapters: queued }, total_chars)
        }
    };

    let engine = Arc::new(
        translate::Engine::build(&config, state.translation_allow_remote)
            .map_err(|error| AppError::BadRequest(error.to_string()))?,
    );
    let job = Arc::new(
        TranslationJob::new(
            new_job_id(),
            id.clone(),
            form.chapter,
            config.target.bcp47,
            engine.label(),
            config.engine_key(),
        )
        .with_scope(scope)
        .with_workers(config.workers),
    );
    {
        let mut jobs = state.translation_jobs.lock().await;
        if jobs.start(Arc::clone(&job)).is_err() {
            return Ok(reader_notice_redirect(
                &id,
                form.chapter,
                full_work,
                "translation_busy",
            ));
        }
    }

    let config = Arc::new(config);
    let bg_state = Arc::clone(&state);
    let bg_job = Arc::clone(&job);
    tokio::spawn(async move {
        let result = match payload {
            WorkPayload::Chapter { source, plan } => {
                translate::run_job(
                    bg_state.store.clone(),
                    engine,
                    Arc::clone(&config),
                    source,
                    *plan,
                    Arc::clone(&bg_job),
                )
                .await
            }
            WorkPayload::Work { chapters } => {
                translate::run_work_job(
                    bg_state.store.clone(),
                    engine,
                    Arc::clone(&config),
                    chapters,
                    Arc::clone(&bg_job),
                )
                .await
            }
        };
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

    let started_notice = match scope {
        JobScope::Work => "translation_work_started",
        JobScope::Chapter => "translation_started",
    };
    Ok(reader_notice_redirect(
        &id,
        form.chapter,
        full_work,
        started_notice,
    ))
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
    body: axum::body::Bytes,
) -> Handled<Redirect> {
    if !state.translation_jobs.lock().await.cancel(&job_id) {
        return Ok(redirect_prefs(
            "error",
            "This translation job is no longer running; start again from the chapter.",
        ));
    }
    let next = if body.is_empty() {
        None
    } else {
        super::writes::parse_form_body(&body)
            .ok()
            .and_then(|fields| fields.get("next").and_then(|vals| vals.first()).cloned())
    };
    if next.as_deref() == Some("/session/translation") {
        return Ok(Redirect::to("/session/translation"));
    }
    Ok(Redirect::to(&format!("/translate/{job_id}")))
}

fn reader_notice_redirect(work_id: &str, chapter: i64, full_work: bool, notice: &str) -> Redirect {
    let view_query = if full_work {
        "&view_full_work=true"
    } else {
        ""
    };
    let notice = notice_text(notice)
        .map(|_| format!("&notice={}", percent_encode(notice, SpaceMode::Percent20)))
        .unwrap_or_default();
    Redirect::to(&format!(
        "/read/{work_id}?chapter={chapter}{view_query}{notice}"
    ))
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
