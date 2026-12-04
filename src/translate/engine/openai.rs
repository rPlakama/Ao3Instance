//! OpenAI Chat Completions adapter.
//!
//! One POST per batch to `{endpoint}/chat/completions`; the model must echo the
//! `[[[SEG:nonce:n]]]` markers, which [`super::prompt`] verifies. This single
//! adapter covers NanoGPT, OpenCode Console, Anthropic's OpenAI-compatible
//! layer, OpenRouter, Ollama, llama.cpp, LM Studio and vLLM.

use serde_json::{Value, json};

use crate::crypto::SecretString;
use crate::error::{Error, Result};

use super::{
    BatchRequest, ModelDiscovery, endpoint_path, get_json, max_output_tokens, parse_batch_content,
    provider_error_message, read_capped, sort_dedup_models,
};
use crate::translate::prompt;

pub struct OpenAiEngine {
    pub(super) http: reqwest::Client,
    pub(super) endpoint: String,
    pub(super) model: String,
    pub(super) key: Option<SecretString>,
}

impl OpenAiEngine {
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
            "model": self.model,
            "messages": [
                {"role": "system", "content": prompt.system},
                {"role": "user", "content": prompt.user},
            ],
            "temperature": 0.2,
            "max_tokens": max_output_tokens(request),
            "stream": false,
        });

        let mut builder = self
            .http
            .post(endpoint_path(&self.endpoint, "chat/completions"))
            .header(reqwest::header::ACCEPT, "application/json")
            .json(&body);
        if let Some(key) = &self.key {
            builder = builder.bearer_auth(key.expose());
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
        parse_batch_content(&content, request)
    }
}

/// Queries `{endpoint}/models` for an OpenAI-compatible or Anthropic provider.
pub(super) async fn list_models(
    http: &reqwest::Client,
    endpoint: &str,
    key: Option<&SecretString>,
    anthropic: bool,
) -> Result<ModelDiscovery> {
    let base = endpoint
        .trim_end_matches('/')
        .strip_suffix("/chat/completions")
        .unwrap_or_else(|| endpoint.trim_end_matches('/'));
    let mut builder = http
        .get(endpoint_path(base, "models"))
        .header(reqwest::header::ACCEPT, "application/json");
    if let Some(key) = key {
        builder = builder.bearer_auth(key.expose());
        if anthropic {
            builder = builder
                .header("x-api-key", key.expose())
                .header("anthropic-version", "2023-06-01");
        }
    }
    let value = get_json(builder, key, "provider").await?;
    if let Some(error) = value.get("error") {
        let message = error
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or("provider error");
        return Err(Error::TranslationFailed(provider_error_message(
            message, 200, key,
        )));
    }
    let models = parse_model_ids(&value);
    let message = if models.is_empty() {
        "Connected — no models returned by endpoint.".to_string()
    } else {
        format!("Connected — {} model(s) available.", models.len())
    };
    Ok(ModelDiscovery { models, message })
}

fn parse_model_ids(value: &Value) -> Vec<String> {
    let mut out = Vec::new();
    if let Some(items) = value.get("data").and_then(Value::as_array) {
        for item in items {
            if let Some(id) = item
                .get("id")
                .or_else(|| item.get("name"))
                .and_then(Value::as_str)
            {
                out.push(id.to_string());
            }
        }
    } else if let Some(items) = value.get("models").and_then(Value::as_array) {
        for item in items {
            if let Some(id) = item
                .get("name")
                .or_else(|| item.get("id"))
                .and_then(Value::as_str)
            {
                out.push(id.to_string());
            }
        }
    } else if let Some(items) = value.as_array() {
        for item in items {
            if let Some(id) = item
                .as_str()
                .or_else(|| item.get("id").and_then(Value::as_str))
            {
                out.push(id.to_string());
            }
        }
    }
    sort_dedup_models(out)
}

/// Extracts the assistant text from a chat-completions response.
fn extract_content(value: &Value, key: Option<&SecretString>) -> Result<String> {
    if let Some(error) = value.get("error") {
        let message = error
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or("provider error");
        return Err(Error::TranslationFailed(provider_error_message(
            message, 200, key,
        )));
    }
    let choice = value
        .get("choices")
        .and_then(|choices| choices.get(0))
        .ok_or_else(|| Error::TranslationMalformed("provider returned no choices".into()))?;
    if let Some(reason) = choice.get("finish_reason").and_then(Value::as_str) {
        if matches!(reason, "content_filter" | "safety") {
            return Err(Error::TranslationRefused(format!(
                "the provider's safety filter stopped the translation (finish_reason {reason})"
            )));
        }
        if reason == "length" {
            return Err(Error::TranslationMalformed(
                "provider response was truncated at the token limit".into(),
            ));
        }
    }
    let message = choice.get("message");
    if let Some(refusal) = message
        .and_then(|message| message.get("refusal"))
        .and_then(Value::as_str)
        && !refusal.trim().is_empty()
    {
        return Err(Error::TranslationRefused(refusal.to_string()));
    }
    let content = message
        .and_then(|message| message.get("content"))
        .or_else(|| choice.get("text"));
    match content {
        Some(Value::String(text)) if !text.trim().is_empty() => Ok(text.clone()),
        Some(Value::Array(parts)) => {
            let mut out = String::new();
            for part in parts {
                if let Some(text) = part.get("text").and_then(Value::as_str) {
                    out.push_str(text);
                }
            }
            if out.trim().is_empty() {
                Err(Error::TranslationMalformed(
                    "provider returned an empty message".into(),
                ))
            } else {
                Ok(out)
            }
        }
        _ => Err(Error::TranslationMalformed(
            "provider returned no message content".into(),
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn content_is_read_from_string_and_parts() {
        let value = json!({"choices":[{"message":{"content":"olá"}}]});
        assert_eq!(extract_content(&value, None).unwrap(), "olá");
        let value = json!({"choices":[{"message":{"content":[{"type":"text","text":"a"},{"type":"text","text":"b"}]}}]});
        assert_eq!(extract_content(&value, None).unwrap(), "ab");
        let value = json!({"choices":[{"text":"plain"}]});
        assert_eq!(extract_content(&value, None).unwrap(), "plain");
    }

    #[test]
    fn refusals_and_errors_are_typed() {
        let value =
            json!({"choices":[{"finish_reason":"content_filter","message":{"content":""}}]});
        assert!(matches!(
            extract_content(&value, None),
            Err(Error::TranslationRefused(_))
        ));
        let value = json!({"choices":[{"message":{"refusal":"I can't help with that."}}]});
        assert!(matches!(
            extract_content(&value, None),
            Err(Error::TranslationRefused(_))
        ));
        let value = json!({"error":{"message":"bad key sk-1"}});
        let key = SecretString::new("sk-1");
        let error = extract_content(&value, Some(&key)).unwrap_err();
        assert!(error.to_string().contains("[redacted]"), "{error}");
        assert!(!error.to_string().contains("sk-1"), "{error}");
        assert!(extract_content(&json!({}), None).is_err());
        let value = json!({"choices":[{"message":{"content":"   "}}]});
        assert!(matches!(
            extract_content(&value, None),
            Err(Error::TranslationMalformed(_))
        ));
        let truncated =
            json!({"choices":[{"finish_reason":"length","message":{"content":"partial"}}]});
        assert!(matches!(
            extract_content(&truncated, None),
            Err(Error::TranslationMalformed(_))
        ));
    }

    #[test]
    fn model_list_parses_openai_and_ollama_shapes_sorted_and_deduped() {
        let openai = json!({
            "data": [
                {"id": "translategemma:4b"},
                {"id": "maternion/hy-mt2:7b"},
                {"id": "translategemma:4b"},
                {"id": "  "}
            ]
        });
        assert_eq!(
            parse_model_ids(&openai),
            vec![
                "maternion/hy-mt2:7b".to_string(),
                "translategemma:4b".to_string()
            ]
        );
        let ollama = json!({
            "models": [
                {"name": "qwen3:14b"},
                {"name": "hy-mt2:1.8b"}
            ]
        });
        assert_eq!(
            parse_model_ids(&ollama),
            vec!["hy-mt2:1.8b".to_string(), "qwen3:14b".to_string()]
        );
    }
}
