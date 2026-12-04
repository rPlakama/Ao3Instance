//! LibreTranslate adapter (self-hosted, Argos/NLLB models).
//!
//! `POST {endpoint}/translate` with repeated `q` fields, `format=html` so the
//! server translates text inside tags and preserves markup, and an optional
//! `glossary` object. The service is normally loopback-only and needs no key;
//! a key is supported for managed instances.

use serde_json::{Map, Value, json};

use crate::ao3::parse::{SpaceMode, percent_encode};
use crate::crypto::SecretString;
use crate::error::{Error, Result};

use super::{
    BatchRequest, ModelDiscovery, endpoint_path, get_json, provider_error_message, read_capped,
};

pub struct LibreTranslateEngine {
    pub(super) http: reqwest::Client,
    pub(super) endpoint: String,
    pub(super) key: Option<SecretString>,
}

impl LibreTranslateEngine {
    pub async fn translate(&self, request: &BatchRequest<'_>) -> Result<Vec<String>> {
        let target = request.target.libre_code().ok_or_else(|| {
            Error::TranslationFailed(format!(
                "LibreTranslate cannot target {} yet; choose another engine",
                request.target.english
            ))
        })?;
        let source = source_code(request.source_hint);

        let mut fields: Vec<(String, String)> = request
            .blocks
            .iter()
            .map(|block| ("q".to_string(), block.clone()))
            .collect();
        fields.push(("source".into(), source.into()));
        fields.push(("target".into(), target.into()));
        fields.push(("format".into(), "html".into()));
        if let Some(key) = &self.key {
            fields.push(("api_key".into(), key.expose().to_string()));
        }
        if !request.glossary.is_empty() {
            fields.push(("glossary".into(), glossary_json(request.glossary)));
        }
        let body = encode_form(&fields);

        let response = self
            .http
            .post(endpoint_path(&self.endpoint, "translate"))
            .header(
                reqwest::header::CONTENT_TYPE,
                "application/x-www-form-urlencoded",
            )
            .header(reqwest::header::ACCEPT, "application/json")
            .body(body)
            .send()
            .await
            .map_err(|e| {
                Error::TranslationUnavailable(format!("LibreTranslate request failed: {e}"))
            })?;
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
            .map_err(|_| Error::TranslationFailed("LibreTranslate returned invalid JSON".into()))?;
        if let Some(error) = value.get("error") {
            return Err(Error::TranslationFailed(format!(
                "LibreTranslate: {}",
                error.as_str().unwrap_or("request rejected")
            )));
        }
        let translated = value
            .get("translatedText")
            .ok_or_else(|| Error::TranslationFailed("LibreTranslate returned no text".into()))?;
        let blocks = match translated {
            Value::String(text) => vec![text.clone()],
            Value::Array(items) => items
                .iter()
                .map(|item| {
                    item.as_str().map(str::to_string).ok_or_else(|| {
                        Error::TranslationFailed(
                            "LibreTranslate returned a non-text segment".into(),
                        )
                    })
                })
                .collect::<Result<Vec<_>>>()?,
            Value::Null | Value::Bool(_) | Value::Number(_) | Value::Object(_) => {
                return Err(Error::TranslationFailed(
                    "LibreTranslate returned an unexpected translatedText".into(),
                ));
            }
        };
        if blocks.len() != request.blocks.len() {
            return Err(Error::TranslationMalformed(format!(
                "LibreTranslate returned {} segments for {} blocks",
                blocks.len(),
                request.blocks.len()
            )));
        }
        Ok(blocks)
    }
}

/// Checks connectivity against `{endpoint}/languages` on LibreTranslate.
pub(super) async fn list_languages(
    http: &reqwest::Client,
    endpoint: &str,
    key: Option<&SecretString>,
) -> Result<ModelDiscovery> {
    let base = endpoint
        .trim_end_matches('/')
        .strip_suffix("/translate")
        .unwrap_or_else(|| endpoint.trim_end_matches('/'));
    let builder = http
        .get(endpoint_path(base, "languages"))
        .header(reqwest::header::ACCEPT, "application/json");
    let value = get_json(builder, key, "LibreTranslate").await?;
    let count = value.as_array().map(|items| items.len()).ok_or_else(|| {
        Error::TranslationFailed("LibreTranslate returned an invalid language list".into())
    })?;
    Ok(ModelDiscovery {
        models: Vec::new(),
        message: format!(
            "Connected — LibreTranslate has {count} language(s) installed (no model selection needed)."
        ),
    })
}

/// Maps AO3's declared language name to a LibreTranslate source code.
///
/// Unknown names fall back to `auto`: detection is part of the API and better
/// than guessing a wrong code.
fn source_code(declared: Option<&str>) -> &'static str {
    declared
        .and_then(crate::translate::languages::from_declared)
        .and_then(|language| language.libre_code())
        .unwrap_or("auto")
}

/// `application/x-www-form-urlencoded` with repeated keys, no `serde_urlencoded`
/// feature required (the rest of the app encodes by hand too).
fn encode_form(fields: &[(String, String)]) -> String {
    fields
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

fn glossary_json(glossary: &[(String, String)]) -> String {
    let mut map = Map::new();
    for (term, translation) in glossary {
        map.insert(term.clone(), Value::String(translation.clone()));
    }
    json!(map).to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn source_codes_map_from_ao3_names() {
        assert_eq!(source_code(Some("English")), "en");
        assert_eq!(source_code(Some("Portuguese (Brazil)")), "pb");
        assert_eq!(source_code(Some("Portuguese")), "pt");
        assert_eq!(source_code(Some("Klingon")), "auto");
        assert_eq!(source_code(None), "auto");
    }

    #[test]
    fn form_encoding_repeats_q_and_escapes_values() {
        let fields = vec![
            ("q".to_string(), "<p>Olá & adeus</p>".to_string()),
            ("q".to_string(), "second".to_string()),
            ("format".to_string(), "html".to_string()),
        ];
        let body = encode_form(&fields);
        assert!(body.starts_with("q=%3Cp%3EOl%C3%A1+%26+adeus%3C%2Fp%3E&q=second&format=html"));
        assert_eq!(body.matches("q=").count(), 2);
        let glossary = glossary_json(&[("Hogwarts".into(), "Hogwarts".into())]);
        assert_eq!(glossary, r#"{"Hogwarts":"Hogwarts"}"#);
    }
}
