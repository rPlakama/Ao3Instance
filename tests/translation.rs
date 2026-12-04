#![allow(
    clippy::expect_used,
    clippy::unwrap_used,
    reason = "integration test target: panics are the assertion mechanism"
)]

//! End-to-end translation: preferences, job progress, caching and the three
//! wire protocols against the in-house mock (no network, no real provider).

mod support;

use std::path::PathBuf;
use std::time::Duration;

use ao3instance::ao3::parse::{SpaceMode, percent_encode};
use ao3instance::ao3::work::parse_work_page;
use ao3instance::config::Config;
use ao3instance::store::Store;
use ao3instance::{db, server};
use support::{Response, Server};

const TRANSLATED: &str = "A lua surgiu sobre a cidade silenciosa, e o rio levou a luz ate o mar.";
const ORIGINAL: &str = "Hello, traveller from the harbour.";

fn temp_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("ao3i-translation-{}-{tag}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("temp dir");
    dir
}

fn form(pairs: &[(&str, &str)]) -> String {
    pairs
        .iter()
        .map(|(key, value)| {
            format!(
                "{}={}",
                percent_encode(key, SpaceMode::Plus),
                percent_encode(value, SpaceMode::Plus)
            )
        })
        .collect::<Vec<_>>()
        .join("&")
}

fn client() -> reqwest::Client {
    reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(30))
        .build()
        .expect("http")
}

struct App {
    root: String,
    store: Store,
    provider: Server,
    _upstream: Server,
    handle: tokio::task::JoinHandle<()>,
}

impl Drop for App {
    fn drop(&mut self) {
        self.handle.abort();
    }
}

async fn start_app(tag: &str, translation: bool, routes: Vec<(String, Response)>) -> App {
    start_app_with_provider(tag, translation, Server::start(routes)).await
}

async fn start_app_with_provider(tag: &str, translation: bool, provider: Server) -> App {
    let upstream = Server::empty();
    let dir = temp_dir(tag);
    let mut pairs = vec![
        ("AO3I_BASE_URL", upstream.url()),
        ("AO3I_DATA_DIR", dir.to_str().expect("utf8 dir").to_string()),
        (
            "XDG_CONFIG_HOME",
            dir.to_str().expect("utf8 dir").to_string(),
        ),
        ("AO3I_MIN_SPACING_MS", "0".to_string()),
        ("AO3I_FLARESOLVERR", "off".to_string()),
    ];
    if translation {
        pairs.push(("AO3I_TRANSLATION", "on".to_string()));
    } else {
        pairs.push(("AO3I_TRANSLATION", "off".to_string()));
    }
    let config = Config::from_pairs(pairs).expect("config");
    let store = Store::new(db::open(&config.db_file).await.expect("db"));
    let app = server::router(&config, store.clone())
        .await
        .expect("router");
    let (root, handle) = support::serve(app).await;
    App {
        root,
        store,
        provider,
        _upstream: upstream,
        handle,
    }
}

/// A cached work whose first chapter is a single paragraph (one batch, so the
/// mock can answer without echoing a job nonce).
async fn seed_work(store: &Store, chapters: usize) {
    let mut page = parse_work_page(
        &std::fs::read_to_string("tests/fixtures/work_single.html").expect("fixture"),
    )
    .expect("fixture parses");
    page.ao3_id = "12345".into();
    page.language = Some("English".into());
    page.chapter_count = chapters;
    page.chapters[0].body_html = format!("<p>{ORIGINAL}</p>");
    page.chapters[0].notes_html = None;
    if chapters > 1 {
        let mut second = page.chapters[0].clone();
        second.index = 2;
        second.title = Some("The Second Chapter".into());
        second.body_html = "<p>Second chapter prose.</p>".into();
        second.ao3_id = Some("99902".into());
        page.chapters.push(second);
    }
    store.upsert_work(&page, "hash").await.expect("seed");
}

fn prefs_form(provider: &str, preset: &str, model: &str, key: &str) -> String {
    form(&[
        ("enabled", "1"),
        ("target", "pt-BR"),
        ("preset", preset),
        ("endpoint", provider),
        ("model", model),
        ("api_key", key),
        ("chunk_chars", "4000"),
        ("notes", "1"),
        ("auto_show", "1"),
        ("glossary", "harbour => porto"),
    ])
}

async fn save_prefs(app: &App, body: &str) -> (reqwest::StatusCode, Option<String>) {
    let http = client();
    let response = http
        .post(format!("{}/session/translation", app.root))
        .header("content-type", "application/x-www-form-urlencoded")
        .body(body.to_string())
        .send()
        .await
        .expect("save prefs");
    let status = response.status();
    let location = response
        .headers()
        .get(reqwest::header::LOCATION)
        .and_then(|value| value.to_str().ok())
        .map(str::to_string);
    (status, location)
}

async fn get_text(app: &App, path: &str) -> String {
    let http = client();
    let response = http
        .get(format!("{}{path}", app.root))
        .send()
        .await
        .expect("get");
    assert_eq!(response.status(), reqwest::StatusCode::OK, "{path}");
    response.text().await.expect("body")
}

async fn start_translation(app: &App, chapter: i64) -> (reqwest::StatusCode, Option<String>) {
    start_translation_lang(app, chapter, Some("pt-BR")).await
}

async fn start_translation_lang(
    app: &App,
    chapter: i64,
    lang: Option<&str>,
) -> (reqwest::StatusCode, Option<String>) {
    let http = client();
    let mut pairs = vec![("chapter", chapter.to_string())];
    if let Some(lang) = lang {
        pairs.push(("lang", lang.to_string()));
    }
    let body = pairs
        .iter()
        .map(|(key, value)| {
            format!(
                "{}={}",
                percent_encode(key, SpaceMode::Plus),
                percent_encode(value, SpaceMode::Plus)
            )
        })
        .collect::<Vec<_>>()
        .join("&");
    let response = http
        .post(format!("{}/read/12345/translate", app.root))
        .header("content-type", "application/x-www-form-urlencoded")
        .body(body)
        .send()
        .await
        .expect("start translation");
    (
        response.status(),
        response
            .headers()
            .get(reqwest::header::LOCATION)
            .and_then(|value| value.to_str().ok())
            .map(str::to_string),
    )
}

/// Polls `/session/translation/jobs` until the active job finishes, returning the latest job JSON.
async fn wait_for_job_result(app: &App, expected_id_not: Option<&str>) -> serde_json::Value {
    let http = client();
    for _ in 0..200 {
        let response = http
            .get(format!("{}/session/translation/jobs", app.root))
            .send()
            .await
            .expect("jobs json");
        assert_eq!(response.status(), reqwest::StatusCode::OK);
        let data: serde_json::Value = response.json().await.expect("jobs payload");
        if data["active"].is_null()
            && let Some(latest) = data["recent"].as_array().and_then(|arr| arr.first())
            && expected_id_not.is_none_or(|prev| latest["id"].as_str() != Some(prev))
        {
            return latest.clone();
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("job did not finish");
}

/// Polls `/session/translation/jobs` until done and returns the reader URL for the translated chapter.
async fn wait_for_job(app: &App) -> String {
    let latest = wait_for_job_result(app, None).await;
    assert_eq!(latest["state"], "done", "job failed: {latest}");
    let work_id = latest["work_id"].as_str().expect("work_id");
    let chapter = latest["chapter_idx"].as_i64().expect("chapter_idx");
    let lang = latest["target_lang"].as_str().expect("target_lang");
    format!("/read/{work_id}?chapter={chapter}&lang={lang}&notice=translation_done")
}

fn openai_route() -> (String, Response) {
    (
        "POST /v1/chat/completions".to_string(),
        Response::json(format!(
            r#"{{"choices":[{{"message":{{"content":"{TRANSLATED}"}},"finish_reason":"stop"}}]}}"#
        )),
    )
}

#[tokio::test]
async fn prefs_save_hides_the_key_and_tests_the_provider() {
    let app = start_app("prefs", true, vec![openai_route()]).await;
    let body = prefs_form(
        &format!("{}/v1", app.provider.url()),
        "custom-openai",
        "test-model",
        "sk-secret-value",
    );
    let (status, location) = save_prefs(&app, &body).await;
    assert_eq!(status, reqwest::StatusCode::SEE_OTHER);
    assert!(
        location.as_deref().unwrap_or("").contains("ok="),
        "{location:?}"
    );

    let page = get_text(&app, location.as_deref().unwrap_or("/session/translation")).await;
    assert!(page.contains("Translation settings saved."), "{page}");
    assert!(page.contains("configured (encrypted)"), "{page}");
    assert!(!page.contains("sk-secret-value"), "key leaked into HTML");

    let raw = app
        .store
        .get_setting("translation.api_key")
        .await
        .expect("setting")
        .expect("stored");
    assert!(
        !raw.contains("sk-secret-value"),
        "key stored in plaintext: {raw}"
    );

    // "Save & test translation" calls the provider once with the sample.
    let test_body = format!(
        "{}&test=1",
        prefs_form(
            &format!("{}/v1", app.provider.url()),
            "custom-openai",
            "test-model",
            ""
        )
    );
    let (status, location) = save_prefs(&app, &test_body).await;
    assert_eq!(status, reqwest::StatusCode::SEE_OTHER);
    let page = get_text(&app, location.as_deref().unwrap_or("/session/translation")).await;
    assert!(page.contains("Test OK in"), "{page}");
    let requests = app.provider.requests();
    assert_eq!(requests.len(), 1, "one probe request");
    let probe = &requests[0];
    assert_eq!(probe.path, "/v1/chat/completions");
    assert_eq!(
        probe.header("authorization"),
        Some("Bearer sk-secret-value")
    );
    assert!(
        probe.header("cookie").is_none(),
        "AO3 cookies must never leave"
    );
    let payload: serde_json::Value = serde_json::from_str(&probe.body).expect("json");
    assert_eq!(payload["model"], "test-model");
    assert!(
        probe.body.contains("English"),
        "the declared source language reaches the prompt: {}",
        probe.body
    );

    // Switching provider without re-entering a key must not reuse the old one.
    let switched = prefs_form("", "openrouter", "some-model", "");
    let (_, location) = save_prefs(&app, &switched).await;
    let page = get_text(&app, location.as_deref().unwrap_or("/session/translation")).await;
    assert!(
        page.contains("API key is required for OpenRouter"),
        "the previous provider's key was reused: {page}"
    );
}

#[tokio::test]
async fn openai_chapter_is_translated_cached_and_toggleable() {
    let app = start_app("openai", true, vec![openai_route()]).await;
    seed_work(&app.store, 1).await;
    let (status, _) = save_prefs(
        &app,
        &prefs_form(
            &format!("{}/v1", app.provider.url()),
            "custom-openai",
            "test-model",
            "sk-secret-value",
        ),
    )
    .await;
    assert_eq!(status, reqwest::StatusCode::SEE_OTHER);

    let (status, location) = start_translation(&app, 1).await;
    assert_eq!(status, reqwest::StatusCode::SEE_OTHER, "{location:?}");
    let redirect = location.expect("reader redirect");
    assert!(
        redirect.starts_with("/read/12345?") && redirect.contains("notice=translation_started"),
        "{redirect}"
    );
    let reader = wait_for_job(&app).await;
    assert!(reader.contains("lang=pt-BR"), "{reader}");

    let translated = get_text(&app, &reader).await;
    assert!(translated.contains(TRANSLATED), "{translated}");
    // The standalone chapter document honours ?lang too.
    let document = get_text(&app, "/read/12345/chapter/1?lang=pt-BR").await;
    assert!(document.contains(TRANSLATED), "{document}");
    assert!(document.contains("Machine translation"), "{document}");
    // Diagnostics expose status and cached blocks, never the key.
    let diagnostics = get_text(&app, "/diagnostics").await;
    assert!(diagnostics.contains("Translation"), "{diagnostics}");
    assert!(diagnostics.contains("cached blocks"), "{diagnostics}");
    assert!(!diagnostics.contains("sk-secret-value"), "{diagnostics}");
    assert!(translated.contains("translation-banner"), "{translated}");
    assert!(translated.contains("Machine translation"), "{translated}");
    assert!(translated.contains("lang=\"pt-BR\""), "{translated}");
    assert!(translated.contains("Show original"), "{translated}");
    assert!(translated.contains("Chapter translated."), "{translated}");

    // Re-reading uses SQLite: no second provider request.
    let before = app.provider.requests().len();
    let again = get_text(&app, "/read/12345?lang=pt-BR").await;
    assert!(again.contains(TRANSLATED), "{again}");
    assert_eq!(
        app.provider.requests().len(),
        before,
        "cache must avoid a call"
    );

    // Auto-show renders the cached translation without ?lang.
    let auto = get_text(&app, "/read/12345").await;
    assert!(auto.contains(TRANSLATED), "{auto}");
    assert!(auto.contains("Show original"), "{auto}");

    // Force the original; the cached translation stays available.
    let original = get_text(&app, "/read/12345?original=1").await;
    assert!(original.contains(ORIGINAL), "{original}");
    assert!(!original.contains(TRANSLATED), "{original}");
    assert!(original.contains("Show translation"), "{original}");

    // Clearing the cache returns the reader to the original text.
    let removed = client()
        .post(format!("{}/session/translation/clear", app.root))
        .send()
        .await
        .expect("clear");
    assert_eq!(removed.status(), reqwest::StatusCode::SEE_OTHER);
    assert_eq!(
        app.store.count_translation_blocks().await.expect("count"),
        0
    );
    let cleared = get_text(&app, "/read/12345").await;
    assert!(cleared.contains(ORIGINAL), "{cleared}");
    assert!(!cleared.contains(TRANSLATED), "{cleared}");
}

#[tokio::test]
async fn multi_block_chapter_is_stored_and_assembled() {
    let long_translated = "T".repeat(600);
    let app = start_app(
        "multi-block",
        true,
        vec![(
            "POST /v1/chat/completions".to_string(),
            Response::json(format!(
                r#"{{"choices":[{{"message":{{"content":"{long_translated}"}},"finish_reason":"stop"}}]}}"#
            )),
        )],
    )
    .await;
    let mut page = parse_work_page(
        &std::fs::read_to_string("tests/fixtures/work_single.html").expect("fixture"),
    )
    .expect("fixture parses");
    page.ao3_id = "12345".into();
    page.language = Some("English".into());
    page.chapter_count = 1;
    page.chapters[0].body_html = format!("<p>{}</p>\n<p>{}</p>", "A".repeat(600), "B".repeat(600));
    page.chapters[0].notes_html = None;
    app.store.upsert_work(&page, "hash").await.expect("seed");
    let body = form(&[
        ("enabled", "1"),
        ("target", "pt-BR"),
        ("preset", "custom-openai"),
        ("endpoint", &format!("{}/v1", app.provider.url())),
        ("model", "test-model"),
        ("api_key", "sk-secret-value"),
        ("chunk_chars", "1000"),
        ("notes", "1"),
        ("auto_show", "1"),
    ]);
    save_prefs(&app, &body).await;
    let (_, _location) = start_translation(&app, 1).await;
    let reader = wait_for_job(&app).await;
    let page = get_text(&app, &reader).await;
    assert_eq!(
        page.matches(&long_translated).count(),
        2,
        "both blocks are translated and assembled in order"
    );
    assert_eq!(app.provider.requests().len(), 2, "one request per batch");
    assert_eq!(
        app.store.count_translation_blocks().await.expect("count"),
        2
    );
}

#[tokio::test]
async fn full_work_mixes_translated_and_original_chapters() {
    let app = start_app("full-work", true, vec![openai_route()]).await;
    seed_work(&app.store, 2).await;
    save_prefs(
        &app,
        &prefs_form(
            &format!("{}/v1", app.provider.url()),
            "custom-openai",
            "test-model",
            "sk-secret-value",
        ),
    )
    .await;
    let (_, _location) = start_translation(&app, 1).await;
    let _ = wait_for_job(&app).await;

    let page = get_text(&app, "/read/12345?view_full_work=true&lang=pt-BR").await;
    assert!(page.contains(TRANSLATED), "{page}");
    assert!(page.contains("Second chapter prose."), "{page}");
    assert!(
        page.contains("1 of 2 rendered chapters translated"),
        "{page}"
    );
    // Chapter navigation preserves the translated view.
    assert!(page.contains("lang=pt-BR"), "{page}");
}

#[tokio::test]
async fn google_generate_content_adapter_is_wired() {
    let app = start_app(
        "google",
        true,
        vec![(
            "POST /v1beta/models/gemini-test:generateContent".to_string(),
            Response::json(format!(
                r#"{{"candidates":[{{"content":{{"parts":[{{"text":"{TRANSLATED}"}}]}},"finishReason":"STOP"}}]}}"#
            )),
        )],
    )
    .await;
    seed_work(&app.store, 1).await;
    save_prefs(
        &app,
        &prefs_form(
            &format!("{}/v1beta", app.provider.url()),
            "gemini",
            "gemini-test",
            "ai-studio-key",
        ),
    )
    .await;
    let (_, _location) = start_translation(&app, 1).await;
    let reader = wait_for_job(&app).await;
    let page = get_text(&app, &reader).await;
    assert!(page.contains(TRANSLATED), "{page}");
    let requests = app.provider.requests();
    assert_eq!(requests.len(), 1, "{requests:?}");
    assert_eq!(requests[0].header("x-goog-api-key"), Some("ai-studio-key"));
    assert!(requests[0].header("cookie").is_none());
}

#[tokio::test]
async fn libretranslate_adapter_sends_html_and_the_brazilian_code() {
    let app = start_app(
        "libre",
        true,
        vec![(
            "POST /translate".to_string(),
            Response::json(format!(r#"{{"translatedText":["{TRANSLATED}"]}}"#)),
        )],
    )
    .await;
    seed_work(&app.store, 1).await;
    let body = form(&[
        ("enabled", "1"),
        ("target", "pt-BR"),
        ("preset", "libretranslate"),
        ("endpoint", &app.provider.url()),
        ("model", ""),
        ("chunk_chars", "1800"),
        ("notes", "1"),
        ("auto_show", "1"),
    ]);
    save_prefs(&app, &body).await;
    let (status, _location) = start_translation(&app, 1).await;
    assert_eq!(status, reqwest::StatusCode::SEE_OTHER);
    let reader = wait_for_job(&app).await;
    let page = get_text(&app, &reader).await;
    assert!(page.contains(TRANSLATED), "{page}");
    let requests = app.provider.requests();
    assert_eq!(requests.len(), 1, "{requests:?}");
    let body = &requests[0].body;
    assert!(body.contains("target=pb"), "{body}");
    assert!(body.contains("source=en"), "{body}");
    assert!(body.contains("format=html"), "{body}");
    assert_eq!(body.matches("q=").count(), 1, "{body}");
}

#[tokio::test]
async fn failed_batch_is_retried_without_repeating_cached_blocks() {
    let long_translated = "T".repeat(600);
    let success = Response::json(format!(
        r#"{{"choices":[{{"message":{{"content":"{long_translated}"}},"finish_reason":"stop"}}]}}"#
    ));
    let provider = Server::start_sequence(vec![(
        "POST /v1/chat/completions".to_string(),
        vec![
            success.clone(),
            Response::json(r#"{"error":{"message":"temporary outage"}}"#.to_string())
                .with_status(503),
            success,
        ],
    )]);
    let app = start_app_with_provider("resume", true, provider).await;
    let mut page = parse_work_page(
        &std::fs::read_to_string("tests/fixtures/work_single.html").expect("fixture"),
    )
    .expect("fixture parses");
    page.ao3_id = "12345".into();
    page.language = Some("English".into());
    page.chapter_count = 1;
    page.chapters[0].body_html = format!("<p>{}</p>\n<p>{}</p>", "A".repeat(600), "B".repeat(600));
    page.chapters[0].notes_html = None;
    app.store.upsert_work(&page, "hash").await.expect("seed");
    let body = form(&[
        ("enabled", "1"),
        ("target", "pt-BR"),
        ("preset", "custom-openai"),
        ("endpoint", &format!("{}/v1", app.provider.url())),
        ("model", "test-model"),
        ("api_key", "sk-secret-value"),
        ("chunk_chars", "1000"),
        ("notes", "1"),
        ("auto_show", "1"),
    ]);
    save_prefs(&app, &body).await;

    let (_, location) = start_translation(&app, 1).await;
    let redirect = location.expect("reader redirect");
    assert!(redirect.contains("translation_started"), "{redirect}");
    let failed_job = wait_for_job_result(&app, None).await;
    assert_eq!(failed_job["state"], "failed", "{failed_job}");
    assert!(
        failed_job["error"]
            .as_str()
            .unwrap_or("")
            .contains("temporary outage"),
        "{failed_job}"
    );
    let failed_id = failed_job["id"].as_str().expect("id").to_string();
    let prefs_page = get_text(&app, "/session/translation").await;
    assert!(prefs_page.contains("temporary outage"), "{prefs_page}");
    assert_eq!(
        app.store.count_translation_blocks().await.expect("count"),
        1,
        "the first batch is cached before the failure"
    );

    // Retry after the failure: only the missing batch is requested again.
    let mut retried = false;
    for _ in 0..100 {
        let (status, location) = start_translation(&app, 1).await;
        assert_eq!(status, reqwest::StatusCode::SEE_OTHER);
        let location = location.expect("location");
        if location.contains("translation_busy") {
            tokio::time::sleep(Duration::from_millis(20)).await;
            continue;
        }
        if location.contains("translation_started") {
            retried = true;
            break;
        }
    }
    assert!(retried, "retry did not start");
    let retried_job = wait_for_job_result(&app, Some(&failed_id)).await;
    assert_eq!(retried_job["state"], "done", "{retried_job}");
    let reader = format!(
        "/read/{}?chapter={}&lang={}",
        retried_job["work_id"].as_str().expect("work_id"),
        retried_job["chapter_idx"],
        retried_job["target_lang"].as_str().expect("lang")
    );
    let page = get_text(&app, &reader).await;
    assert_eq!(page.matches(&long_translated).count(), 2);
    assert_eq!(
        app.store.count_translation_blocks().await.expect("count"),
        2
    );
    assert_eq!(
        app.provider.requests().len(),
        3,
        "two batches on the first run plus the retried one"
    );
}

#[tokio::test]
async fn same_language_and_missing_key_are_refused_early() {
    let app = start_app("same-language", true, vec![openai_route()]).await;
    seed_work(&app.store, 1).await;
    // English work, English target: no translation controls are offered.
    let body = form(&[
        ("enabled", "1"),
        ("target", "en"),
        ("preset", "custom-openai"),
        ("endpoint", &format!("{}/v1", app.provider.url())),
        ("model", "test-model"),
        ("api_key", "sk-secret-value"),
        ("chunk_chars", "4000"),
        ("notes", "1"),
        ("auto_show", "1"),
    ]);
    save_prefs(&app, &body).await;
    let reader = get_text(&app, "/read/12345").await;
    assert!(
        reader.contains("Declared language is already English"),
        "{reader}"
    );
    assert!(!reader.contains("Translate to"), "{reader}");
    let requests = app.provider.requests().len();
    let (status, location) = start_translation_lang(&app, 1, None).await;
    assert_eq!(status, reqwest::StatusCode::SEE_OTHER);
    let location = location.expect("redirect");
    assert!(location.contains("translation_same_language"), "{location}");
    let page = get_text(&app, &location).await;
    assert!(page.contains("already in your target language"), "{page}");
    assert_eq!(app.provider.requests().len(), requests, "no provider call");

    // A cloud preset without a key is rejected before any egress.
    let missing_key = form(&[
        ("enabled", "1"),
        ("target", "pt-BR"),
        ("preset", "nano-gpt"),
        ("model", "some-model"),
        ("clear_key", "1"),
        ("chunk_chars", "4000"),
        ("notes", "1"),
        ("auto_show", "1"),
    ]);
    let (_, location) = save_prefs(&app, &missing_key).await;
    let page = get_text(&app, location.as_deref().unwrap_or("/session/translation")).await;
    assert!(page.contains("API key is required for NanoGPT"), "{page}");
}

#[tokio::test]
async fn inference_consent_is_required_for_a_remote_host() {
    let app = start_app("consent", true, vec![openai_route()]).await;
    let base = form(&[
        ("enabled", "1"),
        ("target", "pt-BR"),
        ("preset", "custom-openai"),
        ("endpoint", "https://inference.example.org/v1"),
        ("model", "test-model"),
        ("api_key", "sk-secret-value"),
        ("chunk_chars", "4000"),
        ("notes", "1"),
        ("auto_show", "1"),
    ]);
    let (_, location) = save_prefs(&app, &base).await;
    let page = get_text(&app, location.as_deref().unwrap_or("/session/translation")).await;
    assert!(page.contains("Confirm that chapter text"), "{page}");

    let consented = format!("{base}&consent=1");
    let (_, location) = save_prefs(&app, &consented).await;
    let page = get_text(&app, location.as_deref().unwrap_or("/session/translation")).await;
    assert!(!page.contains("Confirm that chapter text"), "{page}");
    assert!(page.contains("Data consent"), "{page}");
    let raw = app
        .store
        .get_setting("translation.consent_host")
        .await
        .expect("setting");
    assert_eq!(raw.as_deref(), Some("inference.example.org"));
}

#[tokio::test]
async fn provider_errors_fail_the_job_without_leaking_the_key() {
    let app = start_app(
        "failure",
        true,
        vec![(
            "POST /v1/chat/completions".to_string(),
            Response::json(r#"{"error":{"message":"boom sk-secret-value"}}"#.to_string())
                .with_status(500),
        )],
    )
    .await;
    seed_work(&app.store, 1).await;
    save_prefs(
        &app,
        &prefs_form(
            &format!("{}/v1", app.provider.url()),
            "custom-openai",
            "test-model",
            "sk-secret-value",
        ),
    )
    .await;
    let (_, location) = start_translation(&app, 1).await;
    let redirect = location.expect("reader redirect");
    assert!(redirect.contains("translation_started"), "{redirect}");
    let failed_job = wait_for_job_result(&app, None).await;
    assert_eq!(failed_job["state"], "failed", "{failed_job}");
    let job_id = failed_job["id"].as_str().expect("id");
    let page = get_text(&app, &format!("/translate/{job_id}")).await;
    assert!(page.contains("Translation failed"), "{page}");
    assert!(page.contains("HTTP 500"), "{page}");
    assert!(!page.contains("sk-secret-value"), "key leaked: {page}");
    assert!(page.contains("Try again"), "{page}");

    // Nothing complete was cached, so the reader keeps the original.
    let reader = get_text(&app, "/read/12345").await;
    assert!(reader.contains(ORIGINAL), "{reader}");
    assert!(!reader.contains(TRANSLATED), "{reader}");
}

#[tokio::test]
async fn preferences_reject_bad_targets_and_remote_local_endpoints() {
    let app = start_app("validation", true, vec![openai_route()]).await;
    seed_work(&app.store, 1).await;

    let bad_target = form(&[
        ("enabled", "1"),
        ("target", "xx"),
        ("preset", "ollama"),
        ("model", "translategemma:4b"),
    ]);
    let (status, location) = save_prefs(&app, &bad_target).await;
    assert_eq!(status, reqwest::StatusCode::SEE_OTHER);
    let page = get_text(&app, location.as_deref().unwrap_or("/session/translation")).await;
    assert!(page.contains("Choose a target language"), "{page}");

    // A local engine on a remote host needs the operator opt-in.
    let remote_local = prefs_form(
        "http://10.1.2.3:11434/v1",
        "ollama",
        "translategemma:4b",
        "",
    );
    let (_, location) = save_prefs(&app, &remote_local).await;
    let page = get_text(&app, location.as_deref().unwrap_or("/session/translation")).await;
    assert!(page.contains("must run on this machine"), "{page}");

    // Remote plaintext HTTP is refused too.
    let remote_http = prefs_form("http://example.org/v1", "custom-openai", "m", "k");
    let (_, location) = save_prefs(&app, &remote_http).await;
    let page = get_text(&app, location.as_deref().unwrap_or("/session/translation")).await;
    assert!(page.contains("plaintext HTTP"), "{page}");
}

#[tokio::test]
async fn operator_switch_disables_the_feature() {
    let app = start_app("disabled", false, vec![openai_route()]).await;
    seed_work(&app.store, 1).await;
    let page = get_text(&app, "/session/translation").await;
    assert!(page.contains("AO3I_TRANSLATION=off"), "{page}");
    assert!(!page.contains("name=\"target\""), "{page}");

    let (status, location) = start_translation(&app, 1).await;
    assert_eq!(status, reqwest::StatusCode::SEE_OTHER);
    let location = location.expect("redirect");
    assert!(
        location.contains("Translation%20is%20disabled")
            || location.contains("Translation+is+disabled")
            || location.contains("disabled"),
        "{location}"
    );
    let requests = app.provider.requests();
    assert!(requests.is_empty(), "no egress while disabled");
}

#[tokio::test]
async fn local_engine_translates_chinese_per_paragraph_without_batch_markers() {
    let p1_zh = "第一段<em>中文</em>内容描写着秋夜静谧的长街与微凉月色下的远方钟声。";
    let p2_zh = "第二段内容讲述着旅人沿着寂静的河岸前行并最终看见黎明的微光。";
    let p1_en = "<p>The first <em>Chinese</em> paragraph describes the quiet avenue on an autumn night and the distant bells tolling beneath the cool moonlight.</p>";
    let p2_en = "<p>The second paragraph tells of the traveller walking along the silent riverbank until at last catching sight of the faint light of dawn.</p>";
    let probe_en = "The moonlight fell across the silent city while the river carried its faint shimmer out toward the sea.";

    let provider = Server::start_sequence(vec![(
        "POST /v1/chat/completions".to_string(),
        vec![
            Response::json(format!(
                r#"{{"choices":[{{"message":{{"content":{}}},"finish_reason":"stop"}}]}}"#,
                serde_json::json!(probe_en)
            )),
            Response::json(format!(
                r#"{{"choices":[{{"message":{{"content":{}}},"finish_reason":"stop"}}]}}"#,
                serde_json::json!(p1_en)
            )),
            Response::json(format!(
                r#"{{"choices":[{{"message":{{"content":{}}},"finish_reason":"stop"}}]}}"#,
                serde_json::json!(p2_en)
            )),
        ],
    )]);
    let app = start_app_with_provider("local-zh-en", true, provider).await;

    let mut page = parse_work_page(
        &std::fs::read_to_string("tests/fixtures/work_single.html").expect("fixture"),
    )
    .expect("fixture parses");
    page.ao3_id = "12345".into();
    page.language = Some("中文-普通话 國語".into());
    page.chapter_count = 1;
    page.chapters[0].body_html = format!("<p>{p1_zh}</p>\n<p>{p2_zh}</p>");
    page.chapters[0].notes_html = None;
    app.store.upsert_work(&page, "hash").await.expect("seed");

    let prefs_body = format!(
        "{}&test=1",
        form(&[
            ("enabled", "1"),
            ("target", "en"),
            ("preset", "ollama"),
            ("endpoint", &format!("{}/v1", app.provider.url())),
            ("model", "maternion/hy-mt2:7b"),
            ("chunk_chars", "4000"),
            ("notes", "1"),
            ("auto_show", "1"),
        ])
    );
    let (status, location) = save_prefs(&app, &prefs_body).await;
    assert_eq!(status, reqwest::StatusCode::SEE_OTHER);
    let prefs_page = get_text(&app, location.as_deref().unwrap_or("/session/translation")).await;
    assert!(prefs_page.contains("Test OK in"), "{prefs_page}");

    let (status, _location) = start_translation_lang(&app, 1, Some("en")).await;
    assert_eq!(status, reqwest::StatusCode::SEE_OTHER);
    let reader = wait_for_job(&app).await;
    let rendered = get_text(&app, &reader).await;
    assert!(
        rendered.contains("<em>Chinese</em>"),
        "inline HTML preserved: {rendered}"
    );
    assert!(
        rendered.contains("faint light of dawn"),
        "second paragraph rendered: {rendered}"
    );

    let requests = app.provider.requests();
    assert_eq!(
        requests.len(),
        3,
        "1 probe + 2 per-paragraph requests with 0 retries: {requests:?}"
    );
    let probe_req = &requests[0].body;
    assert!(probe_req.contains("Chinese (Simplified)"), "{probe_req}");
    assert!(probe_req.contains("月光洒在寂静的城市上"), "{probe_req}");
    for req in &requests {
        assert!(
            !req.body.contains("[[[SEG:"),
            "single-block request must omit batch markers: {}",
            req.body
        );
    }
    assert!(requests[1].body.contains(p1_zh), "{}", requests[1].body);
    assert!(!requests[1].body.contains(p2_zh), "{}", requests[1].body);
    assert!(requests[2].body.contains(p2_zh), "{}", requests[2].body);
    assert!(!requests[2].body.contains(p1_zh), "{}", requests[2].body);
}

#[tokio::test]
async fn connect_discovers_models_for_openai_gemini_and_libretranslate() {
    let provider = Server::start(vec![
        (
            "GET /v1/models".to_string(),
            Response::json(
                r#"{"data":[{"id":"translategemma:4b"},{"id":"maternion/hy-mt2:7b"}]}"#.to_string(),
            ),
        ),
        (
            "GET /v1beta/models".to_string(),
            Response::json(
                r#"{"models":[{"name":"models/gemini-3-flash","supportedGenerationMethods":["generateContent"]},{"name":"models/text-embedding-004","supportedGenerationMethods":["embedContent"]}]}"#.to_string(),
            ),
        ),
        (
            "GET /languages".to_string(),
            Response::json(r#"[{"code":"en","name":"English"},{"code":"zh","name":"Chinese"}]"#.to_string()),
        ),
        (
            "GET /err/models".to_string(),
            Response::json(r#"{"error":{"message":"invalid key sk-leaked-connect"}}"#.to_string())
                .with_status(401),
        ),
    ]);
    let app = start_app_with_provider("connect-models", true, provider).await;
    let http = client();

    // 1. OpenAI-compatible / Ollama model discovery (JSON).
    let resp = http
        .post(format!("{}/session/translation/models", app.root))
        .header("accept", "application/json")
        .header("content-type", "application/x-www-form-urlencoded")
        .body(form(&[
            ("preset", "ollama"),
            ("endpoint", &format!("{}/v1", app.provider.url())),
        ]))
        .send()
        .await
        .expect("connect ollama");
    assert_eq!(resp.status(), reqwest::StatusCode::OK);
    let json: serde_json::Value = resp.json().await.expect("json");
    assert_eq!(json["ok"], true, "{json}");
    assert_eq!(
        json["models"],
        serde_json::json!(["maternion/hy-mt2:7b", "translategemma:4b"])
    );

    // 2. Gemini native model discovery (x-goog-api-key, filters out non-generateContent).
    let resp = http
        .post(format!("{}/session/translation/models", app.root))
        .header("accept", "application/json")
        .header("content-type", "application/x-www-form-urlencoded")
        .body(form(&[
            ("preset", "gemini"),
            ("endpoint", &format!("{}/v1beta", app.provider.url())),
            ("api_key", "ai-studio-connect-key"),
        ]))
        .send()
        .await
        .expect("connect gemini");
    let json: serde_json::Value = resp.json().await.expect("json");
    assert_eq!(json["ok"], true, "{json}");
    assert_eq!(json["models"], serde_json::json!(["gemini-3-flash"]));

    // 3. LibreTranslate language check.
    let resp = http
        .post(format!("{}/session/translation/models", app.root))
        .header("accept", "application/json")
        .header("content-type", "application/x-www-form-urlencoded")
        .body(form(&[
            ("preset", "libretranslate"),
            ("endpoint", &app.provider.url()),
        ]))
        .send()
        .await
        .expect("connect libretranslate");
    let json: serde_json::Value = resp.json().await.expect("json");
    assert_eq!(json["ok"], true, "{json}");
    assert!(
        json["message"]
            .as_str()
            .unwrap_or("")
            .contains("2 language(s)"),
        "{json}"
    );

    // 4. Error redacts pasted API key and never forwards a previously saved key to a new provider.
    save_prefs(
        &app,
        &prefs_form(
            &format!("{}/v1", app.provider.url()),
            "custom-openai",
            "test-model",
            "sk-saved-other-provider",
        ),
    )
    .await;
    let resp = http
        .post(format!("{}/session/translation/models", app.root))
        .header("accept", "application/json")
        .header("content-type", "application/x-www-form-urlencoded")
        .body(form(&[
            ("preset", "openrouter"),
            ("endpoint", &format!("{}/err", app.provider.url())),
            ("api_key", "sk-leaked-connect"),
        ]))
        .send()
        .await
        .expect("connect error");
    let json: serde_json::Value = resp.json().await.expect("json");
    assert_eq!(json["ok"], false, "{json}");
    let err_msg = json["error"].as_str().unwrap_or("");
    assert!(!err_msg.contains("sk-leaked-connect"), "{err_msg}");
    assert!(err_msg.contains("[redacted]"), "{err_msg}");

    // Switching to another preset without an API key does not reuse sk-saved-other-provider.
    let resp = http
        .post(format!("{}/session/translation/models", app.root))
        .header("accept", "application/json")
        .header("content-type", "application/x-www-form-urlencoded")
        .body(form(&[
            ("preset", "openrouter"),
            ("endpoint", &format!("{}/v1", app.provider.url())),
        ]))
        .send()
        .await
        .expect("connect missing key");
    let json: serde_json::Value = resp.json().await.expect("json");
    assert_eq!(json["ok"], false, "{json}");
    assert!(
        json["error"]
            .as_str()
            .unwrap_or("")
            .contains("API key is required"),
        "{json}"
    );

    // 5. No-JS fallback renders HTML with the discovered <select name="model">.
    let resp = http
        .post(format!("{}/session/translation/models", app.root))
        .header("content-type", "application/x-www-form-urlencoded")
        .body(form(&[
            ("preset", "ollama"),
            ("endpoint", &format!("{}/v1", app.provider.url())),
            ("target", "en"),
        ]))
        .send()
        .await
        .expect("connect no-js");
    assert_eq!(resp.status(), reqwest::StatusCode::OK);
    let html = resp.text().await.expect("html");
    assert!(
        html.contains("<select id=\"translation_model_select\" name=\"model\""),
        "{html}"
    );
    assert!(html.contains("maternion/hy-mt2:7b"), "{html}");

    let requests = app.provider.requests();
    assert!(
        requests.iter().all(|req| req.header("cookie").is_none()),
        "AO3 cookies must never be sent to translation endpoints"
    );
    let gemini_req = requests
        .iter()
        .find(|req| req.path == "/v1beta/models")
        .expect("gemini request");
    assert_eq!(
        gemini_req.header("x-goog-api-key"),
        Some("ai-studio-connect-key")
    );
}

#[tokio::test]
async fn reader_translate_dropdown_offers_chapter_and_whole_work() {
    let app = start_app("reader-dropdown", true, vec![openai_route()]).await;
    seed_work(&app.store, 2).await;
    save_prefs(
        &app,
        &prefs_form(
            &format!("{}/v1", app.provider.url()),
            "custom-openai",
            "test-model",
            "sk-secret-value",
        ),
    )
    .await;

    let reader = get_text(&app, "/read/12345").await;
    assert!(reader.contains("Just this Chapter"), "{reader}");
    assert!(reader.contains("Whole Work (in background)"), "{reader}");
    assert!(
        reader.contains("name=\"scope\" value=\"chapter\""),
        "{reader}"
    );
    assert!(reader.contains("name=\"scope\" value=\"work\""), "{reader}");
}

#[tokio::test]
async fn whole_work_translates_all_chapters_in_background_with_multiple_workers() {
    let ch1 = "Primeira traducao longa o suficiente para passar pela validacao de tamanho.";
    let ch2 = "Segunda traducao longa o suficiente para passar pela validacao de tamanho.";
    let ch3 = "Terceira traducao longa o suficiente para passar pela validacao de tamanho.";
    let provider = Server::start_sequence(vec![(
        "POST /v1/chat/completions".to_string(),
        vec![
            Response::json(format!(
                r#"{{"choices":[{{"message":{{"content":"{ch1}"}},"finish_reason":"stop"}}]}}"#
            )),
            Response::json(format!(
                r#"{{"choices":[{{"message":{{"content":"{ch2}"}},"finish_reason":"stop"}}]}}"#
            )),
            Response::json(format!(
                r#"{{"choices":[{{"message":{{"content":"{ch3}"}},"finish_reason":"stop"}}]}}"#
            )),
        ],
    )]);
    let app = start_app_with_provider("whole-work", true, provider).await;

    let mut page = parse_work_page(
        &std::fs::read_to_string("tests/fixtures/work_single.html").expect("fixture"),
    )
    .expect("fixture parses");
    page.ao3_id = "12345".into();
    page.language = Some("English".into());
    page.chapter_count = 3;
    page.chapters[0].body_html =
        "<p>First chapter English paragraph with enough length for validation.</p>".into();
    page.chapters[0].notes_html = None;
    let mut second = page.chapters[0].clone();
    second.index = 2;
    second.title = None;
    second.body_html =
        "<p>Second chapter English paragraph with enough length for validation.</p>".into();
    second.ao3_id = Some("99902".into());
    let mut third = page.chapters[0].clone();
    third.index = 3;
    third.title = None;
    third.body_html =
        "<p>Third chapter English paragraph with enough length for validation.</p>".into();
    third.ao3_id = Some("99903".into());
    page.chapters.push(second);
    page.chapters.push(third);
    app.store.upsert_work(&page, "hash").await.expect("seed");

    let prefs_body = form(&[
        ("enabled", "1"),
        ("target", "pt-BR"),
        ("preset", "ollama"),
        ("endpoint", &format!("{}/v1", app.provider.url())),
        ("model", "maternion/hy-mt2:7b"),
        ("chunk_chars", "4000"),
        ("workers", "3"),
        ("notes", "1"),
        ("auto_show", "1"),
    ]);
    save_prefs(&app, &prefs_body).await;

    // `/translation` redirects to `/session/translation` where the Progress segment lives.
    let alias_resp = client()
        .get(format!("{}/translation", app.root))
        .send()
        .await
        .expect("translation alias");
    assert_eq!(alias_resp.status(), reqwest::StatusCode::SEE_OTHER);
    assert_eq!(
        alias_resp
            .headers()
            .get(reqwest::header::LOCATION)
            .and_then(|v| v.to_str().ok()),
        Some("/session/translation")
    );

    let start_resp = client()
        .post(format!("{}/read/12345/translate", app.root))
        .header("content-type", "application/x-www-form-urlencoded")
        .body(form(&[
            ("chapter", "1"),
            ("lang", "pt-BR"),
            ("scope", "work"),
        ]))
        .send()
        .await
        .expect("start whole work");
    assert_eq!(start_resp.status(), reqwest::StatusCode::SEE_OTHER);
    let redirect = start_resp
        .headers()
        .get(reqwest::header::LOCATION)
        .and_then(|v| v.to_str().ok())
        .expect("redirect");
    assert!(
        redirect.contains("/read/12345") && redirect.contains("notice=translation_work_started"),
        "{redirect}"
    );

    let finished = wait_for_job_result(&app, None).await;
    assert_eq!(finished["state"], "done", "{finished}");
    assert_eq!(finished["scope"], "work", "{finished}");
    assert_eq!(finished["workers"], 3, "{finished}");
    assert_eq!(finished["chapters_total"], 3, "{finished}");
    assert_eq!(finished["chapters_done"], 3, "{finished}");

    let prefs_html = get_text(&app, "/session/translation").await;
    assert!(
        prefs_html.contains("data-translation-jobs-panel=\"1\""),
        "{prefs_html}"
    );
    assert!(
        prefs_html.contains("Whole work (3/3 chapters)"),
        "{prefs_html}"
    );

    let full = get_text(&app, "/read/12345?view_full_work=true&lang=pt-BR").await;
    assert!(
        full.contains("Primeira traducao")
            || full.contains("Segunda traducao")
            || full.contains("Terceira traducao"),
        "{full}"
    );
    assert_eq!(app.provider.requests().len(), 3);
    // All 3 chapters are cached (even if worker 2 finished before worker 1).
    assert!(!full.contains("First chapter English paragraph"), "{full}");
    assert!(!full.contains("Second chapter English paragraph"), "{full}");
    assert!(!full.contains("Third chapter English paragraph"), "{full}");
}

#[tokio::test]
async fn single_chapter_parallelizes_paragraphs_across_workers() {
    let provider = Server::start(vec![(
        "POST /v1/chat/completions".to_string(),
        Response::json(
            r#"{"choices":[{"message":{"content":"<p>Translated paragraph with enough length for validation check.</p>"},"finish_reason":"stop"}]}"#
                .to_string(),
        ),
    )]);
    let app = start_app_with_provider("parallel-paragraphs", true, provider).await;

    let mut page = parse_work_page(
        &std::fs::read_to_string("tests/fixtures/work_single.html").expect("fixture"),
    )
    .expect("fixture parses");
    page.ao3_id = "12345".into();
    page.language = Some("English".into());
    page.chapter_count = 1;
    page.chapters[0].body_html = [
        "<p>First original paragraph with enough characters to translate cleanly.</p>",
        "<p>Second original paragraph with enough characters to translate cleanly.</p>",
        "<p>Third original paragraph with enough characters to translate cleanly.</p>",
        "<p>Fourth original paragraph with enough characters to translate cleanly.</p>",
    ]
    .join("\n");
    page.chapters[0].notes_html = None;
    app.store.upsert_work(&page, "hash").await.expect("seed");

    save_prefs(
        &app,
        &form(&[
            ("enabled", "1"),
            ("target", "pt-BR"),
            ("preset", "ollama"),
            ("endpoint", &format!("{}/v1", app.provider.url())),
            ("model", "maternion/hy-mt2:7b"),
            ("chunk_chars", "4000"),
            ("workers", "4"),
            ("notes", "1"),
            ("auto_show", "1"),
        ]),
    )
    .await;

    let (status, location) = start_translation(&app, 1).await;
    assert_eq!(status, reqwest::StatusCode::SEE_OTHER);
    assert!(
        location
            .as_deref()
            .unwrap_or("")
            .contains("notice=translation_started"),
        "{location:?}"
    );
    let reader = wait_for_job(&app).await;
    let rendered = get_text(&app, &reader).await;
    assert_eq!(
        rendered
            .matches("Translated paragraph with enough length")
            .count(),
        4
    );
    assert_eq!(app.provider.requests().len(), 4);
    assert_eq!(
        app.store.count_translation_blocks().await.expect("count"),
        4
    );
}

#[tokio::test]
async fn malformed_batch_splits_down_to_single_segments_and_succeeds() {
    let p1_en = "First original paragraph from the chapter with enough length.";
    let p2_en = "Second original paragraph from the chapter with enough length.";
    let p1_pt = "<p>Primeiro parágrafo traduzido com tamanho suficiente para validar.</p>";
    let p2_pt = "<p>Segundo parágrafo traduzido com tamanho suficiente para validar.</p>";

    let provider = Server::start_sequence(vec![(
        "POST /v1/chat/completions".to_string(),
        vec![
            Response::json(
                r#"{"choices":[{"message":{"content":"Unframed translation without segment markers."},"finish_reason":"stop"}]}"#,
            ),
            Response::json(
                r#"{"choices":[{"message":{"content":"Still missing segment markers on strict retry."},"finish_reason":"stop"}]}"#,
            ),
            Response::json(format!(
                r#"{{"choices":[{{"message":{{"content":{}}},"finish_reason":"stop"}}]}}"#,
                serde_json::json!(p1_pt)
            )),
            Response::json(format!(
                r#"{{"choices":[{{"message":{{"content":{}}},"finish_reason":"stop"}}]}}"#,
                serde_json::json!(p2_pt)
            )),
        ],
    )]);
    let app = start_app_with_provider("split-malformed", true, provider).await;

    let mut page = parse_work_page(
        &std::fs::read_to_string("tests/fixtures/work_single.html").expect("fixture"),
    )
    .expect("fixture parses");
    page.ao3_id = "12345".into();
    page.language = Some("English".into());
    page.chapter_count = 1;
    page.chapters[0].title = None;
    page.chapters[0].body_html = format!("<p>{p1_en}</p><p>&nbsp;</p><p>{p2_en}</p>");
    page.chapters[0].notes_html = None;
    app.store.upsert_work(&page, "hash").await.expect("seed");

    save_prefs(
        &app,
        &prefs_form(
            &format!("{}/v1", app.provider.url()),
            "custom-openai",
            "test-model",
            "sk-secret-value",
        ),
    )
    .await;

    let (status, _) = start_translation(&app, 1).await;
    assert_eq!(status, reqwest::StatusCode::SEE_OTHER);
    let reader = wait_for_job(&app).await;
    let rendered = get_text(&app, &reader).await;
    assert!(
        rendered.contains("Primeiro parágrafo traduzido"),
        "{rendered}"
    );
    assert!(
        rendered.contains("Segundo parágrafo traduzido"),
        "{rendered}"
    );
    assert!(
        rendered.contains("<p>\u{00a0}</p>") || rendered.contains("<p>&nbsp;</p>"),
        "spacer paragraph preserved untouched: {rendered}"
    );

    let requests = app.provider.requests();
    assert_eq!(requests.len(), 4, "2 batch attempts + 2 split singles");
    assert!(
        requests[1]
            .body
            .contains("previous answer lost or merged a segment"),
        "second attempt uses strict retry prompt: {}",
        requests[1].body
    );
    assert!(
        !requests[2].body.contains("[[[SEG:"),
        "split single 1 omits markers: {}",
        requests[2].body
    );
    assert!(
        !requests[3].body.contains("[[[SEG:"),
        "split single 2 omits markers: {}",
        requests[3].body
    );
}

#[tokio::test]
async fn failed_segment_retries_up_to_four_times_and_recovers() {
    let provider = Server::start_sequence(vec![(
        "POST /v1/chat/completions".to_string(),
        vec![
            Response::json(
                r#"{"choices":[{"message":{"content":"<p>ok</p>"},"finish_reason":"stop"}]}"#,
            ),
            Response::json(
                r#"{"choices":[{"message":{"content":"partial"},"finish_reason":"length"}]}"#,
            ),
            Response::json(r#"{"choices":[{"message":{"content":""},"finish_reason":"stop"}]}"#),
            Response::json(format!(
                r#"{{"choices":[{{"message":{{"content":{}}},"finish_reason":"stop"}}]}}"#,
                serde_json::json!(TRANSLATED)
            )),
        ],
    )]);
    let app = start_app_with_provider("four-tries-ok", true, provider).await;
    seed_work(&app.store, 1).await;
    save_prefs(
        &app,
        &prefs_form(
            &format!("{}/v1", app.provider.url()),
            "custom-openai",
            "test-model",
            "sk-secret-value",
        ),
    )
    .await;

    let (status, _) = start_translation(&app, 1).await;
    assert_eq!(status, reqwest::StatusCode::SEE_OTHER);
    let reader = wait_for_job(&app).await;
    let rendered = get_text(&app, &reader).await;
    assert!(rendered.contains(TRANSLATED), "{rendered}");
    assert_eq!(app.provider.requests().len(), 4);
}

#[tokio::test]
async fn failed_segment_stops_after_four_tries_with_clear_error() {
    let provider = Server::start(vec![(
        "POST /v1/chat/completions".to_string(),
        Response::json(r#"{"choices":[{"message":{"content":""},"finish_reason":"stop"}]}"#),
    )]);
    let app = start_app_with_provider("four-tries-fail", true, provider).await;
    seed_work(&app.store, 1).await;
    save_prefs(
        &app,
        &prefs_form(
            &format!("{}/v1", app.provider.url()),
            "custom-openai",
            "test-model",
            "sk-secret-value",
        ),
    )
    .await;

    let (status, _) = start_translation(&app, 1).await;
    assert_eq!(status, reqwest::StatusCode::SEE_OTHER);
    let failed = wait_for_job_result(&app, None).await;
    assert_eq!(failed["state"], "failed", "{failed}");
    let error = failed["error"].as_str().unwrap_or("");
    assert!(error.contains("4 tries"), "{error}");
    assert_eq!(app.provider.requests().len(), 4);
}
