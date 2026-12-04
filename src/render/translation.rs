//! Translation preferences and job-progress pages.
//!
//! Both pages follow AO3's `<fieldset><legend><dl>` form pattern. Secrets are
//! never rendered: the API key only ever appears as "configured" or "not set",
//! and provider errors are already redacted before they reach this module.

use crate::consts;
use crate::store::TranslationRunRow;
use crate::time::format_utc;
use crate::translate::TranslationConfig;
use crate::translate::config::{format_glossary, host_of};
use crate::translate::jobs::{JobScope, JobState, JobStatus};
use crate::translate::languages::{self, Language};
use crate::translate::presets::{EngineFamily, Protocol, TranslationPreset};

use super::chrome::{PageContext, layout_with_class};
use super::components::{flash_error, flash_notice};
use super::escape;
use super::session::{PreferencesTab, preferences_tabs};

/// Everything the preferences page renders.
pub struct TranslationPrefsView<'a> {
    /// Operator switch (`AO3I_TRANSLATION=on`).
    pub allowed: bool,
    pub config: &'a TranslationConfig,
    pub languages: &'static [Language],
    pub presets: &'static [TranslationPreset],
    /// Models returned by an explicit Connect (`POST /session/translation/models`).
    pub discovered_models: &'a [String],
    /// Currently running background translation job, if any.
    pub active_job: Option<&'a JobStatus>,
    /// Recently finished/cancelled/failed jobs from this process.
    pub recent_jobs: &'a [JobStatus],
    pub blocks_cached: i64,
    pub runs: &'a [TranslationRunRow],
    pub notice: Option<&'a str>,
    pub error: Option<&'a str>,
}

pub fn translation_prefs_page(ctx: &PageContext, view: &TranslationPrefsView<'_>) -> String {
    let mut body = String::new();
    body.push_str(&preferences_tabs(PreferencesTab::Translation));
    body.push_str("<h2 class=\"heading\">Translation</h2>");
    body.push_str(&flash_notice(view.notice));
    body.push_str(&flash_error(view.error));

    if !view.allowed {
        body.push_str(
            "<div class=\"flash caution\">Translation is disabled by the operator \
             (<code>AO3I_TRANSLATION=off</code>). The settings below are kept, but no \
             provider will be contacted.</div>",
        );
        body.push_str(&progress_box(view.active_job, view.recent_jobs));
        body.push_str(&status_box(view));
        body.push_str(&runs_table(view.runs));
        return layout_with_class(ctx, "dashboard preferences-translation", &body);
    }

    body.push_str(&progress_box(view.active_job, view.recent_jobs));
    body.push_str(&status_box(view));
    body.push_str(&settings_form(view));
    body.push_str(&runs_table(view.runs));
    body.push_str(
        "<form class=\"verbose preferences\" method=\"post\" action=\"/session/translation/clear\">\
         <fieldset><legend>Cached translations</legend>\
         <p class=\"note\">Machine translations are cached locally so rereading works offline. \
         Removing them frees space; the next translation calls the provider again.</p>\
         <p class=\"submit actions\"><button type=\"submit\">Clear cached translations</button></p>\
         </fieldset></form>",
    );
    layout_with_class(ctx, "dashboard preferences-translation", &body)
}

fn scope_label(status: &JobStatus) -> String {
    match status.scope {
        JobScope::Work => format!(
            "Whole work ({}/{} chapters)",
            status.chapters_done, status.chapters_total
        ),
        JobScope::Chapter => format!("Chapter {}", status.chapter_idx),
    }
}

fn progress_box(active: Option<&JobStatus>, recent: &[JobStatus]) -> String {
    let running_flag = if active.is_some() { "1" } else { "0" };
    let mut inner = String::new();
    if let Some(job) = active {
        let language = languages::by_code(&job.target_lang)
            .map(|language| language.english.to_string())
            .unwrap_or_else(|| job.target_lang.clone());
        let percent = job.percent();
        inner.push_str(&format!(
            "<p class=\"meta\"><strong>Active:</strong> Work \
             <a href=\"/read/{work}?chapter={chapter}\" data-job-work>{work}</a> · \
             <span data-job-scope>{scope}</span> → <span data-job-lang>{language}</span> · \
             <span data-job-engine>{engine}</span> · <span data-job-workers>{workers}</span> worker(s)</p>\
             <p class=\"translation-progress\" role=\"progressbar\" aria-valuemin=\"0\" \
             aria-valuemax=\"100\" aria-valuenow=\"{percent}\" data-job-progressbar>\
             <span style=\"width:{percent}%\"></span></p>\
             <p class=\"meta\" data-job-counts>{done} of {total} blocks translated ({percent}%).</p>\
             <form class=\"inline\" method=\"post\" action=\"/translate/{id}/cancel\" data-job-cancel-form>\
             <input type=\"hidden\" name=\"next\" value=\"/session/translation\">\
             <button type=\"submit\">Cancel</button></form>",
            work = escape(&job.work_id),
            chapter = job.chapter_idx,
            scope = escape(&scope_label(job)),
            language = escape(&language),
            engine = escape(&job.engine_label),
            workers = job.workers,
            percent = percent,
            done = job.done,
            total = job.total,
            id = escape(&job.id),
        ));
    } else if let Some(last) = recent.first() {
        let language = languages::by_code(&last.target_lang)
            .map(|language| language.english.to_string())
            .unwrap_or_else(|| last.target_lang.clone());
        let outcome = match &last.state {
            JobState::Done => format!(
                "Completed · <a href=\"/read/{work}?chapter={chapter}&amp;lang={lang}\">Open translated work</a>",
                work = escape(&last.work_id),
                chapter = last.chapter_idx,
                lang = escape(&last.target_lang),
            ),
            JobState::Cancelled => "Cancelled (completed blocks kept)".to_string(),
            JobState::Failed(err) => format!("Failed: {}", escape(err)),
            JobState::Running => "Running".to_string(),
        };
        inner.push_str(&format!(
            "<p class=\"meta\"><strong>Latest:</strong> Work \
             <a href=\"/read/{work}?chapter={chapter}\">{work}</a> · {scope} → {language} · \
             {done}/{total} blocks · {outcome}</p>",
            work = escape(&last.work_id),
            chapter = last.chapter_idx,
            scope = escape(&scope_label(last)),
            language = escape(&language),
            done = last.done,
            total = last.total,
            outcome = outcome,
        ));
    } else {
        inner.push_str("<p class=\"muted\" data-job-idle>No translation running right now.</p>");
    }

    format!(
        "<div id=\"translation_progress_panel\" class=\"listbox group translation-status \
         translation-active\" data-translation-jobs-panel=\"1\" \
         data-active-running=\"{running_flag}\"><h3 class=\"heading\">Progress</h3>\
         <div class=\"index group\" data-job-body>{inner}</div></div>"
    )
}

fn status_box(view: &TranslationPrefsView<'_>) -> String {
    let config = view.config;
    let configured = if config.api_key.is_some() {
        "configured (encrypted)"
    } else {
        "not set"
    };
    let endpoint = if config.endpoint().is_empty() {
        "no endpoint".to_string()
    } else {
        escape(config.endpoint())
    };
    format!(
        "<div class=\"listbox group translation-status\"><h3 class=\"heading\">Status</h3>\
         <div class=\"index group\">\
         <p class=\"meta\">Feature: <strong>{feature}</strong> · target <strong>{target}</strong> · \
         provider <strong>{engine}</strong></p>\
         <p class=\"meta\">Endpoint <code>{endpoint}</code> · model <code>{model}</code> · \
         workers <strong>{workers}</strong> · API key {configured} · cached blocks {blocks}</p>\
         <p class=\"note\">The source language is the one AO3 declares for each work \
         (usually shown as “Language” on the work page); it is never guessed from the browser. \
         A work already in the target language is not translated.</p>\
         </div></div>",
        feature = if config.enabled {
            "enabled"
        } else {
            "disabled"
        },
        target = escape(&format!(
            "{} ({})",
            config.target.english, config.target.bcp47
        )),
        engine = escape(&config.display()),
        endpoint = endpoint,
        model = escape(if config.model.trim().is_empty() {
            "—"
        } else {
            config.model.trim()
        }),
        workers = config.workers,
        configured = configured,
        blocks = view.blocks_cached,
    )
}

fn settings_form(view: &TranslationPrefsView<'_>) -> String {
    let config = view.config;
    let mut targets = String::new();
    for language in view.languages {
        targets.push_str(&format!(
            "<option value=\"{}\"{}>{}</option>",
            escape(language.bcp47),
            selected(language.bcp47 == config.target.bcp47),
            escape(&language.menu_label()),
        ));
    }

    let mut presets_html = String::new();
    for family in [EngineFamily::Inference, EngineFamily::Local] {
        presets_html.push_str(&format!("<optgroup label=\"{}\">", escape(family.label())));
        for preset in view.presets.iter().filter(|preset| preset.family == family) {
            let protocol = match preset.protocol {
                Protocol::OpenAiChat => "openai",
                Protocol::GoogleGenerate => "google",
                Protocol::LibreTranslate => "libretranslate",
            };
            let preset_host = if preset.endpoint.is_empty() {
                String::new()
            } else {
                host_of(preset.endpoint)
            };
            presets_html.push_str(&format!(
                "<option value=\"{}\"{} data-shows-endpoint=\"{}\" data-endpoint=\"{}\" \
                 data-model-hint=\"{}\" data-protocol=\"{}\" data-remote=\"{}\" \
                 data-host=\"{}\" data-key-required=\"{}\">{}</option>",
                escape(preset.id),
                selected(preset.id == config.preset.id),
                if preset.shows_endpoint() { "1" } else { "0" },
                escape(preset.endpoint),
                escape(preset.model_hint),
                protocol,
                if preset.is_remote_by_default() {
                    "1"
                } else {
                    "0"
                },
                escape(&preset_host),
                if preset.key_required { "1" } else { "0" },
                escape(preset.label),
            ));
        }
        presets_html.push_str("</optgroup>");
    }

    let show_endpoint =
        config.preset.shows_endpoint() || !config.endpoint_override.trim().is_empty();
    let endpoint_hidden = if show_endpoint { "" } else { " hidden" };

    let current_model = config.model.trim();
    let has_discovered = !view.discovered_models.is_empty();
    let model_in_list = current_model.is_empty()
        || view
            .discovered_models
            .iter()
            .any(|model| model == current_model);
    let use_select_as_primary = has_discovered && model_in_list;
    let select_hidden = if has_discovered { "" } else { " hidden" };
    let input_hidden = if use_select_as_primary { " hidden" } else { "" };
    let select_name_attr = if use_select_as_primary {
        " name=\"model\""
    } else {
        ""
    };
    let input_name_attr = if use_select_as_primary {
        ""
    } else {
        " name=\"model\""
    };

    let mut model_options = String::new();
    if has_discovered {
        let selected_model = if current_model.is_empty() {
            view.discovered_models
                .first()
                .map(String::as_str)
                .unwrap_or("")
        } else {
            current_model
        };
        for model in view.discovered_models {
            model_options.push_str(&format!(
                "<option value=\"{}\"{}>{}</option>",
                escape(model),
                selected(model == selected_model),
                escape(model),
            ));
        }
        model_options.push_str(&format!(
            "<option value=\"__custom__\"{}>Enter custom model id\u{2026}</option>",
            selected(!model_in_list),
        ));
    }
    let model_input_value = if use_select_as_primary && current_model.is_empty() {
        view.discovered_models
            .first()
            .map(String::as_str)
            .unwrap_or("")
    } else {
        current_model
    };
    let model_note = if config.preset.protocol == Protocol::LibreTranslate {
        "Ignored by LibreTranslate; it uses its installed language packs."
    } else {
        "Click Connect to load available models from the provider, or type a model id."
    };

    let needs_remote_consent = config.needs_consent();
    let consent_host = if config.endpoint_host().is_empty() {
        "the configured provider".to_string()
    } else {
        config.endpoint_host()
    };
    let local_consent_text = if config.preset.family == EngineFamily::Local {
        "Local provider: chapter text stays on this machine."
    } else {
        "Loopback inference endpoint: nothing leaves this machine."
    };
    let consent = format!(
        "<dt>Data consent</dt><dd>\
         <div data-consent-remote{remote_hidden}>\
         <label class=\"check\"><input type=\"checkbox\" name=\"consent\" value=\"1\"{checked}> \
         I understand chapter text is sent to <code data-consent-host>{host}</code> and may be \
         retained by that provider.</label></div>\
         <p class=\"note\" data-consent-local{local_hidden}>{local_text}</p>\
         </dd>",
        remote_hidden = if needs_remote_consent { "" } else { " hidden" },
        checked = checked(config.consent_is_valid()),
        host = escape(&consent_host),
        local_hidden = if needs_remote_consent { " hidden" } else { "" },
        local_text = local_consent_text,
    );

    let key_note = match config.api_key {
        Some(_) => "A key is stored encrypted; leave the field blank to keep it.",
        None => "No key stored. Local providers usually need none.",
    };

    format!(
        "<form class=\"verbose preferences\" method=\"post\" action=\"/session/translation\" \
         data-translation-form=\"1\">\
         <fieldset><legend>Translation settings</legend>\
         <p class=\"note\">Translate a chapter on demand from the reader. Nothing is sent \
         anywhere until you press a translate button, and the original text is never modified.</p>\
         <dl>\
         <dt>Enable</dt>\
         <dd><label class=\"check\"><input type=\"checkbox\" name=\"enabled\" value=\"1\"{enabled_checked}> \
         Show translation controls in the reader</label></dd>\
         <dt><label for=\"translation_target\">Target language</label></dt>\
         <dd><select id=\"translation_target\" name=\"target\">{targets}</select></dd>\
         <dt><label for=\"translation_preset\">Provider</label></dt>\
         <dd><select id=\"translation_preset\" name=\"preset\">{presets_html}</select>\
         <p class=\"note\">“Inference” calls an LLM API (chapter text leaves this machine). \
         “Local” calls a translation model or service you already run (nothing leaves it).</p></dd>\
         <dt><label for=\"translation_key\">API key</label></dt>\
         <dd><input id=\"translation_key\" type=\"password\" name=\"api_key\" value=\"\" \
         autocomplete=\"new-password\" placeholder=\"{key_placeholder}\">\
         <label class=\"check\"><input type=\"checkbox\" name=\"clear_key\" value=\"1\"> \
         Remove the stored key</label></dd>\
         <dt>Connect</dt>\
         <dd><div class=\"translation-connect-row\">\
         <button type=\"submit\" formaction=\"/session/translation/models\" formnovalidate \
         id=\"translation_connect\">Connect</button>\
         <span id=\"translation_connect_status\" class=\"translation-connect-status note\" \
         aria-live=\"polite\"></span></div></dd>\
         <dt data-endpoint-row{endpoint_hidden}><label for=\"translation_endpoint\">Endpoint</label></dt>\
         <dd data-endpoint-row{endpoint_hidden}><input id=\"translation_endpoint\" type=\"text\" \
         name=\"endpoint\" value=\"{endpoint}\" placeholder=\"{endpoint_placeholder}\">\
         <p class=\"note\">Leave blank to use the provider default shown as placeholder.</p></dd>\
         <dt><label for=\"translation_model\">Model</label></dt>\
         <dd><select id=\"translation_model_select\"{select_name_attr} class=\"translation-model-select\" \
         aria-label=\"Available models\"{select_hidden}>{model_options}</select>\
         <input id=\"translation_model\" type=\"text\"{input_name_attr} value=\"{model}\" \
         placeholder=\"{model_hint}\"{input_hidden}>\
         <p id=\"translation_model_note\" class=\"note\">{model_note}</p></dd>\
         <dt><label for=\"translation_chunk\">Text per request</label></dt>\
         <dd><input id=\"translation_chunk\" type=\"number\" name=\"chunk_chars\" \
         min=\"{chunk_min}\" max=\"{chunk_max}\" step=\"100\" value=\"{chunk}\">\
         <p class=\"note\">Characters of source text batched per Inference API call. \
         Local engines always translate one paragraph per request.</p></dd>\
         <dt><label for=\"translation_workers\">Workers</label></dt>\
         <dd><input id=\"translation_workers\" type=\"number\" name=\"workers\" \
         min=\"{workers_min}\" max=\"{workers_max}\" step=\"1\" value=\"{workers}\">\
         <p class=\"note\">Parallel workers (default 1). With more than 1 worker, single-chapter \
         jobs parallelize paragraphs/batches across workers; whole-work jobs translate 1 chapter \
         per worker.</p></dd>\
         <dt>Options</dt>\
         <dd><label class=\"check\"><input type=\"checkbox\" name=\"notes\" value=\"1\"{notes_checked}> \
         Translate chapter notes too</label>\
         <label class=\"check\"><input type=\"checkbox\" name=\"auto_show\" value=\"1\"{auto_show_checked}> \
         Show a cached translation automatically</label></dd>\
         <dt><label for=\"translation_glossary\">Glossary (optional)</label></dt>\
         <dd><textarea id=\"translation_glossary\" name=\"glossary\" rows=\"5\" \
         placeholder=\"Hogwarts => Hogwarts\nMuggle => trouxa\">{glossary}</textarea>\
         <p class=\"note\">One <code>term =&gt; translation</code> per line. Names are kept \
         paragraph-by-paragraph; the whole chapter is not sent as one block.</p></dd>\
         {consent}\
         </dl>\
         <p class=\"submit actions\">\
         <button type=\"submit\">Save translation settings</button> \
         <button type=\"submit\" name=\"test\" value=\"1\">Save &amp; test translation</button>\
         </p>\
         <p class=\"note\">{key_note} Keys are encrypted at rest (AES-256-GCM) and never \
         displayed again.</p>\
         </fieldset></form>",
        enabled_checked = checked(config.enabled),
        notes_checked = checked(config.translate_notes),
        auto_show_checked = checked(config.auto_show),
        targets = targets,
        presets_html = presets_html,
        endpoint_hidden = endpoint_hidden,
        endpoint = escape(&config.endpoint_override),
        endpoint_placeholder = escape(config.preset.endpoint),
        select_name_attr = select_name_attr,
        select_hidden = select_hidden,
        model_options = model_options,
        input_name_attr = input_name_attr,
        model = escape(model_input_value),
        model_hint = escape(config.preset.model_hint),
        input_hidden = input_hidden,
        model_note = model_note,
        key_placeholder = if config.api_key.is_some() {
            "stored — leave blank to keep"
        } else {
            "paste the provider key"
        },
        chunk_min = consts::TRANSLATION_CHUNK_MIN,
        chunk_max = consts::TRANSLATION_CHUNK_MAX,
        chunk = config.chunk_chars,
        workers_min = consts::TRANSLATION_WORKERS_MIN,
        workers_max = consts::TRANSLATION_WORKERS_MAX,
        workers = config.workers,
        glossary = escape(&format_glossary(&config.glossary)),
        consent = consent,
        key_note = key_note,
    )
}

fn runs_table(runs: &[TranslationRunRow]) -> String {
    if runs.is_empty() {
        return "<h3 class=\"heading\">Recent runs</h3><p class=\"muted\">No translation has run \
                yet.</p>"
            .to_string();
    }
    let mut rows = String::new();
    for run in runs {
        rows.push_str(&format!(
            "<tr><td>{at}</td><td><a href=\"/read/{work}?chapter={chapter}\">{work}</a> \
             ch. {chapter}</td><td>{target}</td><td>{engine}</td><td>{blocks}</td>\
             <td>{chars}</td><td>{latency} ms</td><td>{outcome}</td><td>{error}</td></tr>",
            at = escape(&format_utc(run.at)),
            work = escape(&run.work_id),
            chapter = run.chapter_idx,
            target = escape(&run.target_lang),
            engine = escape(&run.engine),
            blocks = run.blocks,
            chars = run.chars,
            latency = run.latency_ms,
            outcome = escape(&run.outcome),
            error = escape(&truncate(run.error.as_deref().unwrap_or(""), 200)),
        ));
    }
    format!(
        "<h3 class=\"heading\">Recent runs</h3>\
         <table class=\"translation-runs\"><thead><tr><th>When</th><th>Work</th><th>Target</th>\
         <th>Provider</th><th>Blocks</th><th>Chars</th><th>Time</th><th>Outcome</th>\
         <th>Error</th></tr></thead><tbody>{rows}</tbody></table>"
    )
}

/// Progress page for a translation job.
pub fn translation_job_page(ctx: &PageContext, status: &JobStatus, busy: bool) -> String {
    let language = languages::by_code(&status.target_lang)
        .map(|language| language.english.to_string())
        .unwrap_or_else(|| status.target_lang.clone());
    let mut body = String::from("<h2 class=\"heading\">Translation</h2>");
    if busy {
        body.push_str(
            "<div class=\"flash notice\">Another translation is already running; this page shows \
             its progress.</div>",
        );
    }
    let heading = match status.scope {
        JobScope::Work => format!("Whole work → {language}"),
        JobScope::Chapter => format!("Chapter {} → {language}", status.chapter_idx),
    };
    body.push_str(&format!(
        "<div class=\"listbox group\"><h3 class=\"heading\">{heading}</h3>\
         <div class=\"index group\">\
         <p class=\"meta\">Work <a href=\"/read/{work}?chapter={chapter}\">{work}</a> · \
         {scope} · {engine} · {workers} worker(s) · started {started}</p>",
        heading = escape(&heading),
        work = escape(&status.work_id),
        chapter = status.chapter_idx,
        scope = escape(&scope_label(status)),
        engine = escape(&status.engine_label),
        workers = status.workers,
        started = escape(&format_utc(status.started_at)),
    ));
    match &status.state {
        JobState::Running => {
            body.push_str(&format!(
                "<p class=\"translation-progress\" role=\"progressbar\" aria-valuemin=\"0\" \
                 aria-valuemax=\"100\" aria-valuenow=\"{percent}\">\
                 <span style=\"width:{percent}%\"></span></p>\
                 <p class=\"meta\">{done} of {total} blocks translated ({percent}%). \
                 This page refreshes automatically.</p>",
                done = status.done,
                total = status.total,
                percent = status.percent(),
            ));
            body.push_str(&format!(
                "<form class=\"inline\" method=\"post\" action=\"/translate/{id}/cancel\">\
                 <button type=\"submit\">Cancel</button></form>\
                 <p class=\"note\">Blocks already translated are kept; starting again resumes \
                 from there.</p>",
                id = escape(&status.id),
            ));
        }
        JobState::Done => {
            body.push_str(
                "<p class=\"meta\">Done. If this page stays visible, open the reader.</p>",
            );
        }
        JobState::Cancelled => {
            body.push_str(
                "<div class=\"flash notice\">Translation cancelled. Blocks finished before the \
                 cancel are cached.</div>",
            );
            body.push_str(&retry_form(status));
        }
        JobState::Failed(message) => {
            body.push_str(&format!(
                "<div class=\"flash error\"><strong>Translation failed.</strong> {}</div>",
                escape(message)
            ));
            body.push_str(&retry_form(status));
        }
    }
    body.push_str("</div></div>");
    body.push_str(&format!(
        "<ul class=\"navigation actions\"><li><a href=\"/read/{work}?chapter={chapter}\">\
         Back to the chapter</a></li><li><a href=\"/session/translation\">Translation \
         preferences</a></li></ul>",
        work = escape(&status.work_id),
        chapter = status.chapter_idx,
    ));
    layout_with_class(ctx, "dashboard translation-job", &body)
}

fn retry_form(status: &JobStatus) -> String {
    format!(
        "<form class=\"inline\" method=\"post\" action=\"/read/{work}/translate\">\
         <input type=\"hidden\" name=\"chapter\" value=\"{chapter}\">\
         <input type=\"hidden\" name=\"lang\" value=\"{lang}\">\
         <input type=\"hidden\" name=\"scope\" value=\"{scope}\">\
         <button type=\"submit\">Try again</button></form>",
        work = escape(&status.work_id),
        chapter = status.chapter_idx,
        lang = escape(&status.target_lang),
        scope = status.scope.key(),
    )
}

fn selected(is_selected: bool) -> &'static str {
    if is_selected { " selected" } else { "" }
}

fn checked(is_checked: bool) -> &'static str {
    if is_checked { " checked" } else { "" }
}

fn truncate(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_string();
    }
    let mut out: String = text.chars().take(max).collect();
    out.push('…');
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::render::NavSection;
    use crate::translate::languages;
    use crate::translate::presets;

    fn config() -> TranslationConfig {
        TranslationConfig::defaults()
    }

    fn view<'a>(
        config: &'a TranslationConfig,
        runs: &'a [TranslationRunRow],
    ) -> TranslationPrefsView<'a> {
        TranslationPrefsView {
            allowed: true,
            config,
            languages: languages::LANGUAGES,
            presets: presets::PRESETS,
            discovered_models: &[],
            active_job: None,
            recent_jobs: &[],
            blocks_cached: 3,
            runs,
            notice: None,
            error: None,
        }
    }

    #[test]
    fn preferences_page_renders_tabs_engine_families_and_never_the_key() {
        let mut config = config();
        config.preset = presets::by_id("nano-gpt");
        config.model = "deepseek/deepseek-v4.1-flash".into();
        config.api_key = Some(crate::crypto::SecretString::new("sk-hidden-value"));
        config.enabled = true;
        let runs: &[TranslationRunRow] = &[];
        let page = translation_prefs_page(
            &PageContext::new("Translation", NavSection::Session),
            &view(&config, runs),
        );
        assert!(page.contains("preferences-tabs"), "{page}");
        assert!(page.contains("Translation"), "{page}");
        assert!(page.contains("Inference (LLM API)"), "{page}");
        assert!(page.contains("Local (open source model)"), "{page}");
        assert!(page.contains("NanoGPT"), "{page}");
        assert!(page.contains("Português (Brasil) (pt-BR)"), "{page}");
        assert!(page.contains("configured (encrypted)"), "{page}");
        assert!(!page.contains("sk-hidden-value"), "key leaked: {page}");
        assert!(page.contains("Data consent"), "{page}");
        assert!(page.contains("Save &amp; test translation"), "{page}");
        assert!(
            page.contains("<dt data-endpoint-row hidden><label for=\"translation_endpoint\">Endpoint</label></dt>"),
            "nano-gpt hides endpoint by default: {page}"
        );
        let order = [
            "<dt>Enable</dt>",
            "<label for=\"translation_target\">Target language</label>",
            "<label for=\"translation_preset\">Provider</label>",
            "<label for=\"translation_key\">API key</label>",
            "<dt>Connect</dt>",
            "<label for=\"translation_endpoint\">Endpoint</label>",
            "<label for=\"translation_model\">Model</label>",
            "<label for=\"translation_chunk\">Text per request</label>",
            "<label for=\"translation_workers\">Workers</label>",
        ];
        let mut prev = 0;
        for marker in order {
            let pos = page.find(marker).expect("field present");
            assert!(pos > prev, "{marker} out of order in {page}");
            prev = pos;
        }
    }

    #[test]
    fn endpoint_visibility_and_discovered_model_select_render_as_expected() {
        let mut local = config();
        local.preset = presets::by_id("ollama");
        let models = vec![
            "maternion/hy-mt2:7b".to_string(),
            "translategemma:4b".to_string(),
        ];
        let runs: &[TranslationRunRow] = &[];
        let mut v = view(&local, runs);
        v.discovered_models = &models;
        let page =
            translation_prefs_page(&PageContext::new("Translation", NavSection::Session), &v);
        assert!(
            page.contains(
                "<dt data-endpoint-row><label for=\"translation_endpoint\">Endpoint</label></dt>"
            ),
            "local provider shows endpoint: {page}"
        );
        assert!(
            page.contains("<select id=\"translation_model_select\" name=\"model\""),
            "discovered models appear in visible select: {page}"
        );
        assert!(page.contains("maternion/hy-mt2:7b"), "{page}");
        assert!(page.contains("translategemma:4b"), "{page}");
    }

    #[test]
    fn disabled_by_operator_renders_a_read_only_status() {
        let config = config();
        let runs: &[TranslationRunRow] = &[];
        let mut v = view(&config, runs);
        v.allowed = false;
        let page =
            translation_prefs_page(&PageContext::new("Translation", NavSection::Session), &v);
        assert!(page.contains("AO3I_TRANSLATION=off"), "{page}");
        assert!(!page.contains("name=\"target\""), "{page}");
    }

    #[test]
    fn job_page_shows_progress_and_retry_for_failures() {
        let page_context = PageContext::new("Translation", NavSection::Session).with_refresh(2);
        let running = JobStatus {
            id: "abc".into(),
            work_id: "42".into(),
            chapter_idx: 2,
            scope: JobScope::Chapter,
            workers: 2,
            target_lang: "pt-BR".into(),
            engine_label: "LibreTranslate".into(),
            total: 8,
            done: 2,
            chapters_total: 1,
            chapters_done: 0,
            state: JobState::Running,
            started_at: 1_700_000_000,
        };
        let page = translation_job_page(&page_context, &running, true);
        assert!(page.contains("content=\"2\""), "meta refresh: {page}");
        assert!(page.contains("2 of 8 blocks translated (25%)"), "{page}");
        assert!(page.contains("/translate/abc/cancel"), "{page}");
        assert!(
            page.contains("Another translation is already running"),
            "{page}"
        );

        let failed = JobStatus {
            state: JobState::Failed("HTTP 401: bad key [redacted]".into()),
            ..running
        };
        let page = translation_job_page(&page_context, &failed, false);
        assert!(page.contains("bad key [redacted]"), "{page}");
        assert!(page.contains("/read/42/translate"), "{page}");
        assert!(page.contains("Try again"), "{page}");
    }
}
