//! Translation preferences: load/save, endpoint validation and the cache key.
//!
//! Values live in the same `settings` table as the display skin. The provider
//! API key is encrypted with the process key and a purpose AAD, exactly like the
//! AO3 jar and password; it is never stored in plaintext and never logged.
//!
//! Endpoint policy mirrors the FlareSolverr rules: a local service must be
//! loopback, and a remote endpoint must use TLS, unless the operator sets
//! `AO3I_TRANSLATION_ALLOW_REMOTE`.

use crate::config::is_loopback_host;
use crate::consts;
use crate::crypto::{AAD_TRANSLATION, SecretKey, SecretString};
use crate::error::{Error, Result};
use crate::store::Store;
use crate::time::now_secs;

use super::languages::{self, Language};
use super::presets::{self, EngineFamily, Protocol, TranslationPreset};

/// Settings keys (single source of truth for load/save and tests).
pub const KEY_ENABLED: &str = "translation.enabled";
pub const KEY_TARGET: &str = "translation.target";
pub const KEY_PRESET: &str = "translation.preset";
pub const KEY_ENDPOINT: &str = "translation.endpoint";
pub const KEY_MODEL: &str = "translation.model";
pub const KEY_API_KEY: &str = "translation.api_key";
pub const KEY_CHUNK: &str = "translation.chunk_chars";
pub const KEY_WORKERS: &str = "translation.workers";
pub const KEY_NOTES: &str = "translation.notes";
pub const KEY_AUTO_SHOW: &str = "translation.auto_show";
pub const KEY_GLOSSARY: &str = "translation.glossary";
pub const KEY_CONSENT_AT: &str = "translation.consent_at";
pub const KEY_CONSENT_HOST: &str = "translation.consent_host";

/// Everything the translator needs, decrypted for the lifetime of the process.
#[derive(Clone)]
pub struct TranslationConfig {
    pub enabled: bool,
    pub target: &'static Language,
    pub preset: &'static TranslationPreset,
    /// Empty = use the preset's documented default.
    pub endpoint_override: String,
    pub model: String,
    pub api_key: Option<SecretString>,
    pub chunk_chars: usize,
    pub workers: usize,
    pub translate_notes: bool,
    pub auto_show: bool,
    pub glossary: Vec<(String, String)>,
    pub consent_at: i64,
    pub consent_host: String,
}

impl TranslationConfig {
    /// Safe defaults: disabled, local preset, no model, target pt-BR.
    pub fn defaults() -> Self {
        let preset = presets::default_preset();
        Self {
            enabled: false,
            target: languages::default_target(),
            preset,
            endpoint_override: String::new(),
            model: String::new(),
            api_key: None,
            chunk_chars: preset.family.default_chunk_chars(),
            workers: consts::TRANSLATION_WORKERS_DEFAULT,
            translate_notes: true,
            auto_show: true,
            glossary: Vec::new(),
            consent_at: 0,
            consent_host: String::new(),
        }
    }

    /// The endpoint actually called (override or preset default), no trailing `/`.
    pub fn endpoint(&self) -> &str {
        let override_endpoint = self.endpoint_override.trim();
        if override_endpoint.is_empty() {
            self.preset.endpoint
        } else {
            override_endpoint
        }
    }

    /// Host of the effective endpoint, for display and the consent record.
    pub fn endpoint_host(&self) -> String {
        host_of(self.endpoint())
    }

    /// True when the effective endpoint is not loopback.
    pub fn endpoint_is_remote(&self) -> bool {
        !is_loopback_host(&self.endpoint_host())
    }

    /// True when this configuration needs the explicit egress consent.
    pub fn needs_consent(&self) -> bool {
        self.preset.family == EngineFamily::Inference && self.endpoint_is_remote()
    }

    /// Cache key: preset + model. Endpoints are not part of it, so moving a
    /// local server between ports does not throw translations away.
    pub fn engine_key(&self) -> String {
        if self.preset.protocol == Protocol::LibreTranslate {
            format!("{}:default", self.preset.id)
        } else {
            format!("{}:{}", self.preset.id, self.model.trim())
        }
    }

    /// `NanoGPT (Inference (LLM API)) · model` for status lines (no key).
    pub fn display(&self) -> String {
        let model = if self.preset.protocol == Protocol::LibreTranslate {
            "installed models".to_string()
        } else if self.model.trim().is_empty() {
            "no model".to_string()
        } else {
            self.model.trim().to_string()
        };
        format!("{} · {model}", self.preset.display())
    }

    /// Shape validation that applies even while the feature is disabled.
    pub fn validate_shape(&self, allow_remote: bool) -> Result<()> {
        if !(consts::TRANSLATION_CHUNK_MIN..=consts::TRANSLATION_CHUNK_MAX)
            .contains(&self.chunk_chars)
        {
            return Err(Error::Config(format!(
                "translation chunk size must be {}..={} characters",
                consts::TRANSLATION_CHUNK_MIN,
                consts::TRANSLATION_CHUNK_MAX
            )));
        }
        if !(consts::TRANSLATION_WORKERS_MIN..=consts::TRANSLATION_WORKERS_MAX)
            .contains(&self.workers)
        {
            return Err(Error::Config(format!(
                "translation workers must be {}..={}",
                consts::TRANSLATION_WORKERS_MIN,
                consts::TRANSLATION_WORKERS_MAX
            )));
        }
        let glossary_bytes = format_glossary(&self.glossary).len();
        if glossary_bytes > consts::TRANSLATION_MAX_GLOSSARY_BYTES {
            return Err(Error::Config(format!(
                "glossary is too large (limit {} bytes)",
                consts::TRANSLATION_MAX_GLOSSARY_BYTES
            )));
        }
        if !self.model.trim().is_empty() {
            validate_model(&self.model)?;
        }
        let endpoint = self.endpoint().trim();
        if !endpoint.is_empty() {
            parse_endpoint(
                endpoint,
                allow_remote,
                self.preset.family == EngineFamily::Local,
            )?;
        }
        if self.preset.protocol == Protocol::LibreTranslate && self.target.libre_code().is_none() {
            return Err(Error::Config(format!(
                "LibreTranslate cannot target {} yet; choose another engine or language",
                self.target.english
            )));
        }
        Ok(())
    }

    /// Full validation right before saving an enabled configuration or calling
    /// a provider.
    pub fn validate_usable(&self, allow_remote: bool) -> Result<()> {
        if !self.enabled {
            return Err(Error::TranslationDisabled);
        }
        if self.endpoint().trim().is_empty() {
            return Err(Error::Config(
                "choose a translation endpoint for this provider".into(),
            ));
        }
        if self.preset.protocol != Protocol::LibreTranslate && self.model.trim().is_empty() {
            return Err(Error::Config(format!(
                "a model id is required for {}",
                self.preset.label
            )));
        }
        self.validate_shape(allow_remote)?;
        if self.preset.key_required && self.api_key.is_none() {
            return Err(Error::Config(format!(
                "an API key is required for {}",
                self.preset.label
            )));
        }
        Ok(())
    }

    /// Best-effort load: malformed stored values fall back to defaults instead
    /// of preventing startup (same rule as the display skin).
    pub async fn load(store: &Store, key: &SecretKey) -> Self {
        let mut config = Self::defaults();
        config.enabled = get_bool(store, KEY_ENABLED, false).await;
        if let Some(code) = get_text(store, KEY_TARGET).await
            && let Some(language) = languages::by_code(&code)
        {
            config.target = language;
        }
        if let Some(id) = get_text(store, KEY_PRESET).await {
            config.preset = presets::by_id(&id);
        }
        config.endpoint_override = get_text(store, KEY_ENDPOINT).await.unwrap_or_default();
        config.model = get_text(store, KEY_MODEL).await.unwrap_or_default();
        config.chunk_chars = get_text(store, KEY_CHUNK)
            .await
            .and_then(|value| value.parse::<usize>().ok())
            .filter(|chars| {
                (consts::TRANSLATION_CHUNK_MIN..=consts::TRANSLATION_CHUNK_MAX).contains(chars)
            })
            .unwrap_or_else(|| config.preset.family.default_chunk_chars());
        config.workers = get_text(store, KEY_WORKERS)
            .await
            .and_then(|value| value.parse::<usize>().ok())
            .filter(|workers| {
                (consts::TRANSLATION_WORKERS_MIN..=consts::TRANSLATION_WORKERS_MAX)
                    .contains(workers)
            })
            .unwrap_or(consts::TRANSLATION_WORKERS_DEFAULT);
        config.translate_notes = get_bool(store, KEY_NOTES, true).await;
        config.auto_show = get_bool(store, KEY_AUTO_SHOW, true).await;
        config.glossary = parse_glossary(&get_text(store, KEY_GLOSSARY).await.unwrap_or_default());
        config.consent_at = get_text(store, KEY_CONSENT_AT)
            .await
            .and_then(|value| value.parse::<i64>().ok())
            .unwrap_or(0);
        config.consent_host = get_text(store, KEY_CONSENT_HOST).await.unwrap_or_default();
        config.api_key = match get_text(store, KEY_API_KEY).await {
            Some(ciphertext) if !ciphertext.trim().is_empty() => {
                match key.decrypt(AAD_TRANSLATION, ciphertext.trim()) {
                    Ok(plaintext) => Some(SecretString::new(plaintext)),
                    Err(error) => {
                        eprintln!(
                            "stored translation API key could not be decrypted ({error}); ignored"
                        );
                        None
                    }
                }
            }
            _ => None,
        };
        config
    }

    /// Persists every key, encrypting the API key with `AAD_TRANSLATION`.
    pub async fn save(&self, store: &Store, key: &SecretKey) -> Result<()> {
        let encrypted = match &self.api_key {
            Some(secret) => key.encrypt(AAD_TRANSLATION, secret.expose())?,
            None => String::new(),
        };
        store
            .set_setting(KEY_ENABLED, if self.enabled { "1" } else { "0" })
            .await?;
        store.set_setting(KEY_TARGET, self.target.bcp47).await?;
        store.set_setting(KEY_PRESET, self.preset.id).await?;
        store
            .set_setting(KEY_ENDPOINT, self.endpoint_override.trim())
            .await?;
        store.set_setting(KEY_MODEL, self.model.trim()).await?;
        store.set_setting(KEY_API_KEY, &encrypted).await?;
        store
            .set_setting(KEY_CHUNK, &self.chunk_chars.to_string())
            .await?;
        store
            .set_setting(KEY_WORKERS, &self.workers.to_string())
            .await?;
        store
            .set_setting(KEY_NOTES, if self.translate_notes { "1" } else { "0" })
            .await?;
        store
            .set_setting(KEY_AUTO_SHOW, if self.auto_show { "1" } else { "0" })
            .await?;
        store
            .set_setting(KEY_GLOSSARY, &format_glossary(&self.glossary))
            .await?;
        store
            .set_setting(KEY_CONSENT_AT, &self.consent_at.to_string())
            .await?;
        store
            .set_setting(KEY_CONSENT_HOST, &self.consent_host)
            .await?;
        Ok(())
    }

    /// Records the explicit egress consent for the current endpoint host.
    pub fn record_consent(&mut self) {
        let host = self.endpoint_host();
        if self.consent_host != host {
            self.consent_at = now_secs();
            self.consent_host = host;
        }
    }

    /// Drops the consent record (the operator withdrew it).
    pub fn clear_consent(&mut self) {
        self.consent_at = 0;
        self.consent_host.clear();
    }

    /// True when a recorded consent covers the current host.
    pub fn consent_is_valid(&self) -> bool {
        self.consent_at > 0 && self.consent_host == self.endpoint_host()
    }

    /// Consent required by policy but missing for the current host.
    pub fn consent_missing(&self) -> bool {
        self.needs_consent() && !self.consent_is_valid()
    }
}

/// Validates and normalises a provider endpoint.
///
/// * `http(s)://host[:port][/path]`, no credentials, query or fragment.
/// * Plaintext HTTP is allowed only for loopback, unless `allow_remote`.
/// * A local engine's host must be loopback, unless `allow_remote`.
pub fn parse_endpoint(value: &str, allow_remote: bool, local_engine: bool) -> Result<String> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return Err(Error::Config("translation endpoint is empty".into()));
    }
    if trimmed
        .chars()
        .any(|ch| ch.is_control() || ch.is_whitespace())
    {
        return Err(Error::Config(
            "translation endpoint must not contain whitespace or control characters".into(),
        ));
    }
    let Some((scheme, rest)) = trimmed.split_once("://") else {
        return Err(Error::Config(format!(
            "translation endpoint must be an absolute http(s) URL, got {value:?}"
        )));
    };
    let scheme = scheme.to_ascii_lowercase();
    if !matches!(scheme.as_str(), "http" | "https") {
        return Err(Error::Config(format!(
            "translation endpoint must use http or https, got {scheme:?}"
        )));
    }
    if rest.contains(['?', '#']) {
        return Err(Error::Config(
            "translation endpoint must not contain a query string or fragment".into(),
        ));
    }
    if rest.contains('@') {
        return Err(Error::Config(
            "translation endpoint must not contain credentials".into(),
        ));
    }
    let (authority, path) = match rest.split_once('/') {
        Some((authority, path)) => (authority, format!("/{path}")),
        None => (rest, String::new()),
    };
    if authority.is_empty() {
        return Err(Error::Config(format!(
            "translation endpoint has no host: {value:?}"
        )));
    }
    let (host, port) = crate::config::split_host_port("translation endpoint", authority)?;
    if host.is_empty() {
        return Err(Error::Config(format!(
            "translation endpoint has no host: {value:?}"
        )));
    }
    if port == Some(0) {
        return Err(Error::Config(
            "translation endpoint port must not be zero".into(),
        ));
    }
    let loopback = is_loopback_host(host);
    if local_engine && !loopback && !allow_remote {
        return Err(Error::Config(format!(
            "a local translation engine must run on this machine ({host:?} is not loopback); \
             set AO3I_TRANSLATION_ALLOW_REMOTE=1 only for a private container/bridge address"
        )));
    }
    if scheme == "http" && !loopback && !allow_remote {
        return Err(Error::Config(format!(
            "plaintext HTTP to {host:?} would expose the API key and chapter text; use https \
             (or set AO3I_TRANSLATION_ALLOW_REMOTE=1 for a trusted private network)"
        )));
    }
    let path = path.trim_end_matches('/');
    Ok(format!("{scheme}://{authority}{path}"))
}

/// Extracts the host of an endpoint (for consent/status; never a secret).
pub fn host_of(endpoint: &str) -> String {
    let rest = endpoint
        .split_once("://")
        .map_or(endpoint, |(_, rest)| rest);
    let authority = rest.split('/').next().unwrap_or(rest);
    if let Some(stripped) = authority.strip_prefix('[') {
        return stripped.split(']').next().unwrap_or(stripped).to_string();
    }
    authority.split(':').next().unwrap_or(authority).to_string()
}

fn validate_model(model: &str) -> Result<()> {
    let trimmed = model.trim();
    if trimmed.chars().count() > 200 {
        return Err(Error::Config(
            "translation model id is too long (max 200 characters)".into(),
        ));
    }
    if trimmed.chars().any(|ch| ch.is_control()) {
        return Err(Error::Config(
            "translation model id contains control characters".into(),
        ));
    }
    Ok(())
}

/// Parses the glossary textarea: one `term => translation` per line.
///
/// Blank lines and `#` comments are ignored; malformed lines are skipped rather
/// than failing the whole save.
pub fn parse_glossary(text: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let Some((term, translation)) = line
            .split_once("=>")
            .or_else(|| line.split_once("->"))
            .or_else(|| line.split_once('='))
        else {
            continue;
        };
        let term = term.trim();
        let translation = translation.trim();
        if term.is_empty() || translation.is_empty() {
            continue;
        }
        out.push((term.to_string(), translation.to_string()));
        if out.len() >= 200 {
            break;
        }
    }
    out
}

/// Serialises the glossary back into the textarea format.
pub fn format_glossary(glossary: &[(String, String)]) -> String {
    glossary
        .iter()
        .map(|(term, translation)| format!("{term} => {translation}"))
        .collect::<Vec<_>>()
        .join("\n")
}

async fn get_text(store: &Store, key: &str) -> Option<String> {
    store.get_setting(key).await.ok().flatten()
}

async fn get_bool(store: &Store, key: &str, default: bool) -> bool {
    get_text(store, key)
        .await
        .map(|value| matches!(value.trim(), "1" | "true" | "on" | "yes"))
        .unwrap_or(default)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::crypto::SecretKey;

    fn cfg() -> TranslationConfig {
        TranslationConfig::defaults()
    }

    #[test]
    fn endpoint_policy_matches_the_solver_rules() {
        for good in [
            "http://127.0.0.1:5000",
            "http://localhost:11434/v1",
            "https://nano-gpt.com/api/v1",
            "https://api.anthropic.com/v1/",
            "http://[::1]:8080/v1",
        ] {
            assert!(
                parse_endpoint(good, false, false).is_ok(),
                "endpoint {good:?} must be accepted"
            );
        }
        assert_eq!(
            parse_endpoint("https://api.anthropic.com/v1/", false, false).unwrap(),
            "https://api.anthropic.com/v1"
        );
        for bad in [
            "",
            "nano-gpt.com/api/v1",
            "ftp://127.0.0.1:5000",
            "http://user:pass@127.0.0.1:5000",
            "http://127.0.0.1:5000/?x=1",
            "http://127.0.0.1:5000/#frag",
            "http://127.0.0.1:0",
            "http://127.0.0.1:notaport",
            "http://127.0.0.1:5000/a b",
            "https://",
        ] {
            assert!(
                parse_endpoint(bad, false, false).is_err(),
                "endpoint {bad:?} must be rejected"
            );
        }
        // Plaintext HTTP to a remote host needs the operator opt-in.
        assert!(parse_endpoint("http://10.1.2.3:5000", false, false).is_err());
        assert!(parse_endpoint("http://10.1.2.3:5000", true, false).is_ok());
        // A local engine must be loopback even over https.
        assert!(parse_endpoint("https://10.1.2.3:11434", false, true).is_err());
        assert!(parse_endpoint("https://10.1.2.3:11434", true, true).is_ok());
        assert_eq!(host_of("https://nano-gpt.com/api/v1"), "nano-gpt.com");
        assert_eq!(host_of("http://[::1]:8080/v1"), "::1");
    }

    #[test]
    fn usable_configuration_requires_endpoint_model_and_key() {
        let mut config = cfg();
        assert!(matches!(
            config.validate_usable(false),
            Err(Error::TranslationDisabled)
        ));
        config.enabled = true;
        // Ollama default endpoint is set, but the model is free text.
        assert!(config.validate_usable(false).is_err());
        config.model = "translategemma:4b".into();
        assert!(config.validate_usable(false).is_ok());
        config.preset = presets::by_id("nano-gpt");
        assert!(config.validate_usable(false).is_err(), "key required");
        config.api_key = Some(SecretString::new("sk-test"));
        assert!(config.validate_usable(false).is_ok());
        config.preset = presets::by_id("libretranslate");
        config.model.clear();
        config.target = languages::by_code("yue").expect("yue");
        assert!(
            config.validate_usable(false).is_err(),
            "LibreTranslate cannot target yue"
        );
        config.target = languages::default_target();
        assert!(config.validate_usable(false).is_ok());
    }

    #[test]
    fn shape_validation_is_lenient_while_disabled() {
        let mut config = cfg();
        config.model.clear();
        assert!(config.validate_shape(false).is_ok());
        config.chunk_chars = 10;
        assert!(config.validate_shape(false).is_err());
        config.chunk_chars = 4_000;
        config.workers = 0;
        assert!(config.validate_shape(false).is_err());
        config.workers = 17;
        assert!(config.validate_shape(false).is_err());
        config.workers = 2;
        assert!(config.validate_shape(false).is_ok());
        config.endpoint_override = "http://example.org".into();
        assert!(config.validate_shape(false).is_err());
        config.endpoint_override.clear();
        config.endpoint_override = "http://127.0.0.1:5000".into();
        assert!(config.validate_shape(false).is_ok());
        config.model = "x".repeat(300);
        assert!(config.validate_shape(false).is_err());
    }

    #[test]
    fn glossary_round_trips_and_skips_noise() {
        let text = "# names\nHogwarts => Hogwarts\n  Potions  ->  Poções\nBad line\nA = B\n";
        let glossary = parse_glossary(text);
        assert_eq!(
            glossary,
            vec![
                ("Hogwarts".to_string(), "Hogwarts".to_string()),
                ("Potions".to_string(), "Poções".to_string()),
                ("A".to_string(), "B".to_string())
            ]
        );
        assert_eq!(
            format_glossary(&glossary),
            "Hogwarts => Hogwarts\nPotions => Poções\nA => B"
        );
        let many = (0..300)
            .map(|index| format!("t{index} = v{index}"))
            .collect::<Vec<_>>()
            .join("\n");
        assert_eq!(parse_glossary(&many).len(), 200);
    }

    #[test]
    fn engine_key_includes_the_model_but_not_the_endpoint() {
        let mut config = cfg();
        config.model = "translategemma:4b".into();
        assert_eq!(config.engine_key(), "ollama:translategemma:4b");
        config.endpoint_override = "http://127.0.0.1:9999/v1".into();
        assert_eq!(config.engine_key(), "ollama:translategemma:4b");
        config.preset = presets::by_id("libretranslate");
        assert_eq!(config.engine_key(), "libretranslate:default");
    }

    #[test]
    fn consent_tracks_the_endpoint_host() {
        let mut config = cfg();
        config.preset = presets::by_id("nano-gpt");
        config.model = "m".into();
        config.api_key = Some(SecretString::new("k"));
        assert!(config.needs_consent());
        assert!(config.consent_missing());
        config.record_consent();
        assert!(config.consent_is_valid());
        assert!(!config.consent_missing());
        config.endpoint_override = "https://other.example/v1".into();
        assert!(config.consent_missing(), "host change invalidates consent");
        config.clear_consent();
        assert!(!config.consent_is_valid());
        // A loopback inference endpoint needs no consent.
        config.endpoint_override = "http://127.0.0.1:8080/v1".into();
        assert!(!config.needs_consent());
    }

    #[tokio::test]
    async fn settings_round_trip_and_key_is_encrypted() {
        let dir = std::env::temp_dir().join(format!("ao3i-translate-cfg-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let pool = crate::db::open(&dir.join("t.db")).await.unwrap();
        let store = Store::new(pool);
        let key_file = dir.join("key");
        let key = SecretKey::load_or_create(&key_file).unwrap();

        let mut config = TranslationConfig::defaults();
        config.enabled = true;
        config.preset = presets::by_id("nano-gpt");
        config.model = "deepseek/deepseek-v4.1-flash".into();
        config.api_key = Some(SecretString::new("sk-secret-value"));
        config.target = languages::by_code("es").expect("es");
        config.chunk_chars = 3_000;
        config.workers = 4;
        config.translate_notes = false;
        config.auto_show = false;
        config.glossary = parse_glossary("Hogwarts => Hogwarts");
        config.record_consent();
        config.save(&store, &key).await.unwrap();

        let raw_key = store.get_setting(KEY_API_KEY).await.unwrap().unwrap();
        assert!(!raw_key.contains("sk-secret-value"), "{raw_key}");
        assert!(store.get_setting(KEY_ENABLED).await.unwrap().unwrap() == "1");

        let loaded = TranslationConfig::load(&store, &key).await;
        assert!(loaded.enabled);
        assert_eq!(loaded.preset.id, "nano-gpt");
        assert_eq!(loaded.model, "deepseek/deepseek-v4.1-flash");
        assert_eq!(loaded.target.bcp47, "es");
        assert_eq!(loaded.chunk_chars, 3_000);
        assert_eq!(loaded.workers, 4);
        assert!(!loaded.translate_notes);
        assert!(!loaded.auto_show);
        assert_eq!(loaded.glossary.len(), 1);
        assert_eq!(
            loaded.api_key.as_ref().map(|secret| secret.expose()),
            Some("sk-secret-value")
        );
        assert!(loaded.consent_is_valid());

        // A corrupt ciphertext degrades to "no key" instead of panicking.
        store.set_setting(KEY_API_KEY, "deadbeef").await.unwrap();
        let loaded = TranslationConfig::load(&store, &key).await;
        assert!(loaded.api_key.is_none());
    }
}
