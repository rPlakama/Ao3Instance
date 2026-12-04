//! Wire adapters for the translation providers.
//!
//! Three protocols cover every preset:
//! * [`openai`] — Chat Completions (NanoGPT, OpenCode, Claude's compatibility
//!   layer, OpenRouter, Ollama, llama.cpp/LM Studio/vLLM).
//! * [`google`] — Gemini `models/{model}:generateContent`.
//! * [`libretranslate`] — the self-hosted LibreTranslate REST API.
//!
//! This module owns the transport policy shared by all three: redirects are
//! never followed, loopback endpoints bypass any proxy, responses are capped,
//! provider errors are redacted and the AO3 cookie jar is never attached (the
//! client here has no jar at all).

mod google;
mod libretranslate;
mod openai;

use crate::consts;
use crate::crypto::SecretString;
use crate::error::{Error, Result};

use super::config::{TranslationConfig, parse_endpoint};
use super::languages::Language;
use super::presets::{EngineFamily, Protocol, TranslationPreset};

pub use google::GoogleEngine;
pub use libretranslate::LibreTranslateEngine;
pub use openai::OpenAiEngine;

/// Models (or capabilities) discovered by querying a provider endpoint.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelDiscovery {
    pub models: Vec<String>,
    pub message: String,
}

/// One translation request: a batch of sanitized HTML blocks.
pub struct BatchRequest<'a> {
    /// AO3's declared source language name, when the page carried one.
    pub source_hint: Option<&'a str>,
    pub target: &'a Language,
    pub blocks: &'a [String],
    pub glossary: &'a [(String, String)],
    /// Per-batch random marker namespace (see `translate::prompt`).
    pub nonce: &'a str,
    /// Retry with a stricter instruction after a malformed answer.
    pub strict: bool,
}

/// The configured engine, dispatched by protocol.
pub enum Engine {
    OpenAi(OpenAiEngine),
    Google(GoogleEngine),
    Libre(LibreTranslateEngine),
}

impl Engine {
    /// Builds the engine from validated preferences.
    pub fn build(config: &TranslationConfig, allow_remote: bool) -> Result<Self> {
        config.validate_usable(allow_remote)?;
        let endpoint = config.endpoint().trim_end_matches('/').to_string();
        let key = config
            .api_key
            .as_ref()
            .map(|secret| SecretString::new(secret.expose()));
        match config.preset.protocol {
            Protocol::OpenAiChat => Ok(Self::OpenAi(OpenAiEngine {
                http: build_client(&endpoint)?,
                endpoint,
                model: config.model.trim().to_string(),
                key,
            })),
            Protocol::GoogleGenerate => Ok(Self::Google(GoogleEngine {
                http: build_client(&endpoint)?,
                endpoint,
                model: config.model.trim().to_string(),
                key,
            })),
            Protocol::LibreTranslate => Ok(Self::Libre(LibreTranslateEngine {
                http: build_client(&endpoint)?,
                endpoint,
                key,
            })),
        }
    }

    /// Human label for banners and diagnostics (never the key).
    pub fn label(&self) -> String {
        match self {
            Self::OpenAi(engine) => format!("OpenAI-compatible · {}", engine.model),
            Self::Google(engine) => format!("Google Gemini · {}", engine.model),
            Self::Libre(_) => "LibreTranslate".to_string(),
        }
    }

    /// Translates one batch, returning one string per input block.
    pub async fn translate(&self, request: &BatchRequest<'_>) -> Result<Vec<String>> {
        let translated = match self {
            Self::OpenAi(engine) => engine.translate(request).await?,
            Self::Google(engine) => engine.translate(request).await?,
            Self::Libre(engine) => engine.translate(request).await?,
        };
        if translated.len() != request.blocks.len() {
            return Err(Error::TranslationMalformed(format!(
                "provider returned {} segments for {} blocks",
                translated.len(),
                request.blocks.len()
            )));
        }
        Ok(translated)
    }

    /// Translates a fixed sample; used by "Save & test translation".
    pub async fn probe(&self, target: &Language) -> Result<String> {
        let (sample, source_hint) = if target.matches_declared("English") {
            (consts::TRANSLATION_PROBE_TEXT_ZH, "Chinese (Simplified)")
        } else {
            (consts::TRANSLATION_PROBE_TEXT, "English")
        };
        let blocks = vec![sample.to_string()];
        let nonce = "probe";
        let translated = self
            .translate(&BatchRequest {
                source_hint: Some(source_hint),
                target,
                blocks: &blocks,
                glossary: &[],
                nonce,
                strict: false,
            })
            .await?;
        translated
            .into_iter()
            .next()
            .ok_or_else(|| Error::TranslationFailed("provider returned no translation".into()))
    }
}

fn build_client(endpoint: &str) -> Result<reqwest::Client> {
    build_client_with_timeout(endpoint, consts::TRANSLATION_REQUEST_TIMEOUT)
}

fn build_client_with_timeout(
    endpoint: &str,
    timeout: std::time::Duration,
) -> Result<reqwest::Client> {
    let mut builder = reqwest::Client::builder()
        .user_agent(consts::USER_AGENT)
        .connect_timeout(consts::CONNECT_TIMEOUT)
        .timeout(timeout)
        // Redirects are never data for an API: a 302 to a login page means the
        // endpoint is wrong, not that we should forward the API key elsewhere.
        .redirect(reqwest::redirect::Policy::none());
    if crate::config::is_loopback_host(&super::config::host_of(endpoint)) {
        // A proxy inherited from the environment would only add a way to leak
        // the key and the chapter text somewhere unexpected.
        builder = builder.no_proxy();
    }
    builder
        .build()
        .map_err(|e| Error::TranslationUnavailable(format!("build translation client: {e}")))
}

/// Queries a provider endpoint for available models (or installed languages for LibreTranslate).
pub async fn discover_models(
    preset: &'static TranslationPreset,
    endpoint: &str,
    key: Option<&SecretString>,
    allow_remote: bool,
) -> Result<ModelDiscovery> {
    let normalized = parse_endpoint(endpoint, allow_remote, preset.family == EngineFamily::Local)?;
    if preset.key_required && key.is_none() {
        return Err(Error::Config(format!(
            "an API key is required for {}",
            preset.label
        )));
    }
    let http = build_client_with_timeout(&normalized, consts::REQUEST_TIMEOUT)?;
    match preset.protocol {
        Protocol::OpenAiChat => {
            openai::list_models(&http, &normalized, key, preset.id == "claude").await
        }
        Protocol::GoogleGenerate => google::list_models(&http, &normalized, key).await,
        Protocol::LibreTranslate => libretranslate::list_languages(&http, &normalized, key).await,
    }
}

/// Sends a model-discovery `GET`, checks status with key redaction, and parses JSON.
pub(super) async fn get_json(
    builder: reqwest::RequestBuilder,
    key: Option<&SecretString>,
    provider_label: &str,
) -> Result<serde_json::Value> {
    let response = builder.send().await.map_err(|e| {
        Error::TranslationUnavailable(format!("{provider_label} connection failed: {e}"))
    })?;
    let status = response.status().as_u16();
    let text = read_capped(response).await?;
    if !(200..300).contains(&status) {
        return Err(Error::TranslationFailed(provider_error_message(
            &text, status, key,
        )));
    }
    serde_json::from_str(&text)
        .map_err(|_| Error::TranslationFailed(format!("{provider_label} returned invalid JSON")))
}

/// Trims, deduplicates, sorts case-insensitively, and caps model names.
pub(super) fn sort_dedup_models(models: Vec<String>) -> Vec<String> {
    let mut cleaned: Vec<String> = models
        .into_iter()
        .map(|model| model.trim().to_string())
        .filter(|model| !model.is_empty())
        .collect();
    cleaned.sort_by(|left, right| {
        left.to_ascii_lowercase()
            .cmp(&right.to_ascii_lowercase())
            .then_with(|| left.cmp(right))
    });
    cleaned.dedup();
    cleaned.truncate(500);
    cleaned
}

/// Joins a base endpoint with a protocol path, tolerating users who pasted the
/// full URL into the endpoint field.
pub(crate) fn endpoint_path(endpoint: &str, suffix: &str) -> String {
    let endpoint = endpoint.trim_end_matches('/');
    if endpoint.ends_with(suffix) {
        endpoint.to_string()
    } else {
        format!("{endpoint}/{suffix}")
    }
}

/// Reads a response body with the translation cap, never buffering past it.
pub(crate) async fn read_capped(mut response: reqwest::Response) -> Result<String> {
    let mut out: Vec<u8> = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|e| Error::TranslationUnavailable(format!("read provider response: {e}")))?
    {
        if out.len() + chunk.len() > consts::TRANSLATION_MAX_RESPONSE_BYTES {
            return Err(Error::TranslationFailed(
                "provider response exceeded the size limit".into(),
            ));
        }
        out.extend_from_slice(&chunk);
    }
    String::from_utf8(out)
        .map_err(|_| Error::TranslationFailed("provider response was not valid UTF-8".into()))
}

/// Turns a provider error body into a short, redacted, single-line message.
pub(crate) fn provider_error_message(
    body: &str,
    status: u16,
    key: Option<&SecretString>,
) -> String {
    let parsed = serde_json::from_str::<serde_json::Value>(body).ok();
    let message = parsed
        .as_ref()
        .and_then(|value| {
            value
                .get("error")
                .and_then(|error| error.get("message"))
                .or_else(|| value.get("error"))
                .or_else(|| value.get("message"))
                .and_then(|value| value.as_str())
        })
        .unwrap_or(body);
    let message = redact(message, key);
    let message = message.trim();
    if message.is_empty() {
        format!("provider returned HTTP {status}")
    } else {
        format!("HTTP {status}: {message}")
    }
}

/// Removes the API key (and control characters) from a log/display string.
pub(crate) fn redact(message: &str, key: Option<&SecretString>) -> String {
    let mut out = message.to_string();
    if let Some(key) = key
        && !key.expose().is_empty()
    {
        out = out.replace(key.expose(), "[redacted]");
    }
    let cleaned: String = out
        .chars()
        .map(|ch| if ch.is_control() { ' ' } else { ch })
        .collect();
    let cleaned = cleaned.trim();
    let mut clipped: String = cleaned.chars().take(300).collect();
    if cleaned.chars().count() > 300 {
        clipped.push('…');
    }
    clipped
}

/// Parses a provider response into segments, mapping marker mismatches to
/// [`Error::TranslationMalformed`] so the runner can retry or bisect.
pub(super) fn parse_batch_content(
    content: &str,
    request: &BatchRequest<'_>,
) -> Result<Vec<String>> {
    super::prompt::parse_response_detailed(content, request.blocks.len(), request.nonce).map_err(
        |err| Error::TranslationMalformed(format!("provider returned a malformed batch ({err})")),
    )
}

/// Token budget for one batch: scales with script density plus headroom.
pub(crate) fn max_output_tokens(request: &BatchRequest<'_>) -> u32 {
    let (mut cjk, mut non_cjk) = (0usize, 0usize);
    for block in request.blocks {
        let (block_cjk, block_non_cjk) = super::html::script_counts(&super::html::text_of(block));
        cjk += block_cjk;
        non_cjk += block_non_cjk;
    }
    let marker_overhead = if request.blocks.len() > 1 {
        request.blocks.len() * 24
    } else {
        0
    };
    u32::try_from(non_cjk / 2 + cjk * 3 + marker_overhead + 512)
        .unwrap_or(8_192)
        .clamp(512, 8_192)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn endpoints_join_without_duplicating_paths() {
        assert_eq!(
            endpoint_path("https://api.example/v1", "chat/completions"),
            "https://api.example/v1/chat/completions"
        );
        assert_eq!(
            endpoint_path(
                "https://api.example/v1/chat/completions",
                "chat/completions"
            ),
            "https://api.example/v1/chat/completions"
        );
        assert_eq!(
            endpoint_path("http://127.0.0.1:5000/", "translate"),
            "http://127.0.0.1:5000/translate"
        );
    }

    #[test]
    fn error_messages_are_short_redacted_and_single_line() {
        let key = SecretString::new("sk-super-secret");
        let message = provider_error_message(
            r#"{"error":{"message":"Incorrect API key sk-super-secret\nline two"}}"#,
            401,
            Some(&key),
        );
        assert!(message.starts_with("HTTP 401: "), "{message}");
        assert!(!message.contains("sk-super-secret"), "{message}");
        assert!(message.contains("[redacted]"), "{message}");
        assert!(!message.contains('\n'), "{message}");
        assert!(message.len() < 320, "{message}");
        assert_eq!(
            provider_error_message("not json", 500, None),
            "HTTP 500: not json"
        );
        assert_eq!(
            provider_error_message("", 502, None),
            "provider returned HTTP 502"
        );
    }

    #[test]
    fn token_budget_is_bounded() {
        let blocks = vec!["<p>short</p>".to_string()];
        let request = BatchRequest {
            source_hint: None,
            target: super::super::languages::default_target(),
            blocks: &blocks,
            glossary: &[],
            nonce: "n",
            strict: false,
        };
        assert_eq!(max_output_tokens(&request), 514);
        let long = vec![format!("<p>{}</p>", "x".repeat(40_000))];
        let request = BatchRequest {
            source_hint: None,
            target: super::super::languages::default_target(),
            blocks: &long,
            glossary: &[],
            nonce: "n",
            strict: false,
        };
        assert_eq!(max_output_tokens(&request), 8_192);
        let cjk = vec![format!("<p>{}</p>", "字".repeat(1_000))];
        let request = BatchRequest {
            source_hint: None,
            target: super::super::languages::default_target(),
            blocks: &cjk,
            glossary: &[],
            nonce: "n",
            strict: false,
        };
        assert!(max_output_tokens(&request) >= 2_512);
    }
}
