//! Google Gemini adapter (`generativelanguage.googleapis.com`).
//!
//! Google AI Studio keys use the native `generateContent` API; there is no
//! dependency on the OpenAI compatibility layer. The batch marker contract is
//! the same as the other LLM engines.

use serde_json::{Value, json};

use crate::ao3::parse::{SpaceMode, percent_encode};
use crate::crypto::SecretString;
use crate::error::{Error, Result};

use super::{BatchRequest, max_output_tokens, provider_error_message, read_capped, redact};
use crate::translate::prompt;

pub struct GoogleEngine {
    pub(super) http: reqwest::Client,
    pub(super) endpoint: String,
    pub(super) model: String,
    pub(super) key: Option<SecretString>,
}

impl GoogleEngine {
    pub async fn translate(&self, request: &BatchRequest<'_>) -> Result<Vec<String>> {
        let prompt = prompt::build(
            request.source_hint,
            request.target,
            request.blocks,
            request.nonce,
            request.glossary,
            request.strict,
        );
        let body = json!({
            "systemInstruction": {"parts": [{"text": prompt.system}]},
            "contents": [{"role": "user", "parts": [{"text": prompt.user}]}],
            "generationConfig": {
                "temperature": 0.2,
                "maxOutputTokens": max_output_tokens(request),
            },
        });
        let mut builder = self
            .http
            .post(self.generate_url())
            .header(reqwest::header::ACCEPT, "application/json")
            .json(&body);
        if let Some(key) = &self.key {
            builder = builder.header("x-goog-api-key", key.expose());
        }
        let response = builder
            .send()
            .await
            .map_err(|e| Error::TranslationUnavailable(format!("provider request failed: {e}")))?;
        let status = response.status().as_u16();
        let text = read_capped(response).await?;
        if !(200..300).contains(&status) {
            return Err(Error::TranslationFailed(provider_error_message(
                &text,
                status,
                self.key.as_ref(),
            )));
        }
        let value: Value = serde_json::from_str(&text)
            .map_err(|_| Error::TranslationFailed("provider returned invalid JSON".into()))?;
        let content = extract_content(&value, self.key.as_ref())?;
        prompt::parse_response(&content, request.blocks.len(), request.nonce).ok_or_else(|| {
            Error::TranslationFailed(
                "provider returned a malformed batch (missing, repeated or empty segment)".into(),
            )
        })
    }

    fn generate_url(&self) -> String {
        let base = self.endpoint.trim_end_matches('/');
        if base.contains(":generateContent") {
            return base.to_string();
        }
        let model = percent_encode(self.model.trim(), SpaceMode::Percent20);
        format!("{base}/models/{model}:generateContent")
    }
}

/// Extracts the first candidate's text, or a typed refusal.
fn extract_content(value: &Value, key: Option<&SecretString>) -> Result<String> {
    if let Some(error) = value.get("error") {
        let message = error
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or("provider error");
        return Err(Error::TranslationFailed(format!(
            "provider error: {}",
            redact(message, key)
        )));
    }
    if let Some(reason) = value
        .get("promptFeedback")
        .and_then(|feedback| feedback.get("blockReason"))
        .and_then(Value::as_str)
    {
        return Err(Error::TranslationRefused(format!(
            "the provider blocked the prompt ({reason})"
        )));
    }
    let candidate = value
        .get("candidates")
        .and_then(|candidates| candidates.get(0))
        .ok_or_else(|| Error::TranslationFailed("provider returned no candidates".into()))?;
    if let Some(reason) = candidate.get("finishReason").and_then(Value::as_str)
        && matches!(
            reason,
            "SAFETY" | "PROHIBITED_CONTENT" | "BLOCKLIST" | "SPII" | "RECITATION"
        )
    {
        return Err(Error::TranslationRefused(format!(
            "the provider stopped the translation (finishReason {reason})"
        )));
    }
    let parts = candidate
        .get("content")
        .and_then(|content| content.get("parts"))
        .and_then(Value::as_array)
        .ok_or_else(|| Error::TranslationFailed("provider returned an empty candidate".into()))?;
    let mut out = String::new();
    for part in parts {
        if let Some(text) = part.get("text").and_then(Value::as_str) {
            out.push_str(text);
        }
    }
    if out.trim().is_empty() {
        return Err(Error::TranslationFailed(
            "provider returned an empty message".into(),
        ));
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn candidate_text_is_concatenated() {
        let value = json!({"candidates":[{"content":{"parts":[{"text":"a"},{"text":"b"}]},"finishReason":"STOP"}]});
        assert_eq!(extract_content(&value, None).unwrap(), "ab");
    }

    #[test]
    fn blocked_and_empty_answers_are_typed() {
        let value = json!({"promptFeedback":{"blockReason":"SAFETY"}});
        assert!(matches!(
            extract_content(&value, None),
            Err(Error::TranslationRefused(_))
        ));
        let value = json!({"candidates":[{"finishReason":"SAFETY","content":{"parts":[]}}]});
        assert!(matches!(
            extract_content(&value, None),
            Err(Error::TranslationRefused(_))
        ));
        let value = json!({"candidates":[{"content":{"parts":[]}}]});
        assert!(extract_content(&value, None).is_err());
        let value = json!({"error":{"message":"bad key sk-2","status":"UNAUTHENTICATED"}});
        let key = SecretString::new("sk-2");
        let error = extract_content(&value, Some(&key)).unwrap_err();
        assert!(!error.to_string().contains("sk-2"), "{error}");
    }

    #[test]
    fn generate_url_uses_the_native_api_shape() {
        let engine = GoogleEngine {
            http: reqwest::Client::new(),
            endpoint: "https://generativelanguage.googleapis.com/v1beta".into(),
            model: "gemini-3-flash".into(),
            key: None,
        };
        assert_eq!(
            engine.generate_url(),
            "https://generativelanguage.googleapis.com/v1beta/models/gemini-3-flash:generateContent"
        );
        let full = GoogleEngine {
            http: reqwest::Client::new(),
            endpoint: "https://example.test/models/x:generateContent".into(),
            model: "ignored".into(),
            key: None,
        };
        assert_eq!(
            full.generate_url(),
            "https://example.test/models/x:generateContent"
        );
    }
}
