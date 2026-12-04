//! Translation preferences and job-progress pages.
//!
//! Both pages follow AO3's `<fieldset><legend><dl>` form pattern. Secrets are
//! never rendered: the API key only ever appears as "configured" or "not set",
//! and provider errors are already redacted before they reach this module.

use crate::consts;
use crate::store::TranslationRunRow;
use crate::time::format_utc;
use crate::translate::TranslationConfig;
use crate::translate::config::format_glossary;
use crate::translate::jobs::{JobState, JobStatus};
use crate::translate::languages::{self, Language};
use crate::translate::presets::{EngineFamily, TranslationPreset};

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
        body.push_str(&status_box(view));
        body.push_str(&runs_table(view.runs));
        return layout_with_class(ctx, "dashboard preferences-translation", &body);
    }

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
         engine <strong>{engine}</strong></p>\
         <p class=\"meta\">Endpoint <code>{endpoint}</code> · model <code>{model}</code> · \
         API key {configured} · cached blocks {blocks}</p>\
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
            presets_html.push_str(&format!(
                "<option value=\"{}\"{}>{}</option>",
                escape(preset.id),
                selected(preset.id == config.preset.id),
                escape(preset.label),
            ));
        }
        presets_html.push_str("</optgroup>");
    }

    let mut hints = String::new();
    for preset in view.presets {
        hints.push_str(&format!(
            "<li><code>{}</code> — {}</li>",
            escape(preset.id),
            escape(preset.model_hint),
        ));
    }

    let consent = if config.needs_consent() {
        format!(
            "<dt>Data consent</dt>\
             <dd><label class=\"check\"><input type=\"checkbox\" name=\"consent\" value=\"1\"{}> \
             I understand chapter text is sent to <code>{}</code> and may be retained by that \
             provider.</label></dd>",
            checked(config.consent_is_valid()),
            escape(&config.endpoint_host()),
        )
    } else if config.preset.family == EngineFamily::Local {
        "<dt>Data consent</dt><dd><p class=\"note\">Local engine: the chapter text stays on \
         this machine.</p></dd>"
            .to_string()
    } else {
        "<dt>Data consent</dt><dd><p class=\"note\">Loopback inference endpoint: nothing leaves \
         this machine.</p></dd>"
            .to_string()
    };

    let key_note = match config.api_key {
        Some(_) => "A key is stored encrypted; leave the field blank to keep it.",
        None => "No key stored. Local engines usually need none.",
    };

    format!(
        "<form class=\"verbose preferences\" method=\"post\" action=\"/session/translation\">\
         <fieldset><legend>Translation settings</legend>\
         <p class=\"note\">Translate a chapter on demand from the reader. Nothing is sent \
         anywhere until you press a translate button, and the original text is never modified.</p>\
         <dl>\
         <dt>Enabled</dt>\
         <dd><label class=\"check\"><input type=\"checkbox\" name=\"enabled\" value=\"1\"{}> \
         Show translation controls in the reader</label></dd>\
         <dt><label for=\"translation_target\">Target language</label></dt>\
         <dd><select id=\"translation_target\" name=\"target\">{targets}</select></dd>\
         <dt><label for=\"translation_preset\">Engine</label></dt>\
         <dd><select id=\"translation_preset\" name=\"preset\">{presets_html}</select>\
         <p class=\"note\">“Inference” calls an LLM API (chapter text leaves this machine). \
         “Local” calls a translation model or service you already run (nothing leaves it).</p>\
         <details class=\"preset-hints\"><summary>Model examples per provider</summary>\
         <ul>{hints}</ul></details></dd>\
         <dt><label for=\"translation_endpoint\">Endpoint</label></dt>\
         <dd><input id=\"translation_endpoint\" type=\"text\" name=\"endpoint\" \
         value=\"{endpoint}\" placeholder=\"{endpoint_placeholder}\">\
         <p class=\"note\">Leave blank to use the provider default shown as placeholder.</p></dd>\
         <dt><label for=\"translation_model\">Model</label></dt>\
         <dd><input id=\"translation_model\" type=\"text\" name=\"model\" value=\"{model}\" \
         placeholder=\"{model_hint}\">\
         <p class=\"note\">Free-text model id; provider catalogs change, so no default is forced. \
         Ignored by LibreTranslate.</p></dd>\
         <dt><label for=\"translation_key\">API key</label></dt>\
         <dd><input id=\"translation_key\" type=\"password\" name=\"api_key\" value=\"\" \
         autocomplete=\"new-password\" placeholder=\"{key_placeholder}\">\
         <label class=\"check\"><input type=\"checkbox\" name=\"clear_key\" value=\"1\"> \
         Remove the stored key</label></dd>\
         <dt><label for=\"translation_chunk\">Text per request</label></dt>\
         <dd><input id=\"translation_chunk\" type=\"number\" name=\"chunk_chars\" \
         min=\"{chunk_min}\" max=\"{chunk_max}\" step=\"100\" value=\"{chunk}\">\
         <p class=\"note\">Characters of source text batched per Inference API call. \
         Local engines always translate one paragraph per request.</p></dd>\
         <dt>Options</dt>\
         <dd><label class=\"check\"><input type=\"checkbox\" name=\"notes\" value=\"1\"{}> \
         Translate chapter notes too</label>\
         <label class=\"check\"><input type=\"checkbox\" name=\"auto_show\" value=\"1\"{}> \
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
        checked(config.enabled),
        checked(config.translate_notes),
        checked(config.auto_show),
        targets = targets,
        presets_html = presets_html,
        hints = hints,
        endpoint = escape(&config.endpoint_override),
        endpoint_placeholder = escape(config.preset.endpoint),
        model = escape(config.model.trim()),
        model_hint = escape(config.preset.model_hint),
        key_placeholder = if config.api_key.is_some() {
            "stored — leave blank to keep"
        } else {
            "paste the provider key"
        },
        chunk_min = consts::TRANSLATION_CHUNK_MIN,
        chunk_max = consts::TRANSLATION_CHUNK_MAX,
        chunk = config.chunk_chars,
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
         <th>Engine</th><th>Blocks</th><th>Chars</th><th>Time</th><th>Outcome</th>\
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
    body.push_str(&format!(
        "<div class=\"listbox group\"><h3 class=\"heading\">Chapter {chapter} → {language}</h3>\
         <div class=\"index group\">\
         <p class=\"meta\">Work <a href=\"/read/{work}?chapter={chapter}\">{work}</a> · \
         engine {engine} · started {started}</p>",
        chapter = status.chapter_idx,
        language = escape(&language),
        work = escape(&status.work_id),
        engine = escape(&status.engine_label),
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
         <button type=\"submit\">Try again</button></form>",
        work = escape(&status.work_id),
        chapter = status.chapter_idx,
        lang = escape(&status.target_lang),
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
            target_lang: "pt-BR".into(),
            engine_label: "LibreTranslate".into(),
            total: 8,
            done: 2,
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
