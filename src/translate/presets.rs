//! Translation engine presets: the two families the preferences page exposes.
//!
//! Every cloud preset speaks one of two documented wire protocols (OpenAI Chat
//! Completions or Google `generateContent`); every local preset is a service the
//! operator already runs (Ollama, llama.cpp/LM Studio/vLLM, LibreTranslate).
//! Nothing here is a build dependency and no model is downloaded by this app.
//!
//! Model ids are deliberately *not* defaulted: provider catalogs change weekly,
//! so the form keeps a free-text model field with a per-preset hint.

use std::fmt;

/// The two configuration types exposed by the preferences page.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EngineFamily {
    /// A remote (or loopback) LLM API, billed per token: NanoGPT, Gemini, Claude...
    Inference,
    /// An open-source translation model the operator runs locally.
    Local,
}

impl EngineFamily {
    pub fn label(self) -> &'static str {
        match self {
            Self::Inference => "Inference (LLM API)",
            Self::Local => "Local (open source model)",
        }
    }

    pub fn default_chunk_chars(self) -> usize {
        match self {
            Self::Inference => crate::consts::TRANSLATION_CHUNK_DEFAULT_INFERENCE,
            Self::Local => crate::consts::TRANSLATION_CHUNK_DEFAULT_LOCAL,
        }
    }
}

impl fmt::Display for EngineFamily {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Inference => "inference",
            Self::Local => "local",
        })
    }
}

/// The HTTP shape a preset speaks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Protocol {
    /// `POST {endpoint}/chat/completions`.
    OpenAiChat,
    /// `POST {endpoint}/models/{model}:generateContent`.
    GoogleGenerate,
    /// `POST {endpoint}/translate` (form data, `format=html`).
    LibreTranslate,
}

/// One selectable provider preset.
#[derive(Debug, Clone, Copy)]
pub struct TranslationPreset {
    /// Stable id persisted in `translation.preset`.
    pub id: &'static str,
    /// Human label in the preferences select.
    pub label: &'static str,
    pub family: EngineFamily,
    pub protocol: Protocol,
    /// Default base URL; empty means the operator must supply one.
    pub endpoint: &'static str,
    /// Free-text hint for the model field (never a hardcoded default).
    pub model_hint: &'static str,
    /// Does this preset require an API key to be useful?
    pub key_required: bool,
}

impl TranslationPreset {
    /// `nano-gpt (Inference)` for status lines. Never includes a key.
    pub fn display(&self) -> String {
        format!("{} ({})", self.label, self.family.label())
    }

    /// True when the preset's endpoint is expected to be a hosted API.
    pub fn is_remote_by_default(&self) -> bool {
        !self.endpoint.is_empty() && !crate::config::is_loopback_host(authority_host(self.endpoint))
    }

    /// True when the operator configures or customizes the endpoint URL
    /// (custom OpenAI-compatible and all local providers).
    pub fn shows_endpoint(&self) -> bool {
        self.family == EngineFamily::Local || self.id == "custom-openai"
    }
}

/// All presets, in menu order: inference first, then local.
pub const PRESETS: &[TranslationPreset] = &[
    TranslationPreset {
        id: "nano-gpt",
        label: "NanoGPT",
        family: EngineFamily::Inference,
        protocol: Protocol::OpenAiChat,
        endpoint: "https://nano-gpt.com/api/v1",
        model_hint: "e.g. deepseek/deepseek-v4.1-flash or anthropic/claude-haiku-5.5",
        key_required: true,
    },
    TranslationPreset {
        id: "opencode",
        label: "OpenCode Console",
        family: EngineFamily::Inference,
        protocol: Protocol::OpenAiChat,
        endpoint: "https://opencode.ai/inference/openai/v1",
        model_hint: "e.g. deepseek-v4.1-flash or claude-haiku-5.5 (Go plan: /inference/go/openai/v1)",
        key_required: true,
    },
    TranslationPreset {
        id: "gemini",
        label: "Google AI Studio (Gemini)",
        family: EngineFamily::Inference,
        protocol: Protocol::GoogleGenerate,
        endpoint: "https://generativelanguage.googleapis.com/v1beta",
        model_hint: "e.g. gemini-3-flash or gemini-3-flash-lite",
        key_required: true,
    },
    TranslationPreset {
        id: "claude",
        label: "Anthropic Claude",
        family: EngineFamily::Inference,
        protocol: Protocol::OpenAiChat,
        endpoint: "https://api.anthropic.com/v1",
        model_hint: "e.g. claude-haiku-5.5 (Anthropic's OpenAI-compatible endpoint)",
        key_required: true,
    },
    TranslationPreset {
        id: "openrouter",
        label: "OpenRouter",
        family: EngineFamily::Inference,
        protocol: Protocol::OpenAiChat,
        endpoint: "https://openrouter.ai/api/v1",
        model_hint: "e.g. google/gemini-3-flash or anthropic/claude-haiku-5.5",
        key_required: true,
    },
    TranslationPreset {
        id: "custom-openai",
        label: "Other OpenAI-compatible API",
        family: EngineFamily::Inference,
        protocol: Protocol::OpenAiChat,
        endpoint: "",
        model_hint: "model id the endpoint expects",
        key_required: false,
    },
    TranslationPreset {
        id: "ollama",
        label: "Ollama (local)",
        family: EngineFamily::Local,
        protocol: Protocol::OpenAiChat,
        endpoint: "http://127.0.0.1:11434/v1",
        model_hint: "e.g. translategemma:4b, maternion/hy-mt2:7b",
        key_required: false,
    },
    TranslationPreset {
        id: "llamacpp",
        label: "llama.cpp / LM Studio / vLLM (local)",
        family: EngineFamily::Local,
        protocol: Protocol::OpenAiChat,
        endpoint: "http://127.0.0.1:8080/v1",
        model_hint: "model name exposed by llama-server, LM Studio or vLLM",
        key_required: false,
    },
    TranslationPreset {
        id: "libretranslate",
        label: "LibreTranslate (local)",
        family: EngineFamily::Local,
        protocol: Protocol::LibreTranslate,
        endpoint: "http://127.0.0.1:5000",
        model_hint: "ignored: LibreTranslate uses its installed Argos/NLLB models",
        key_required: false,
    },
];

/// Default for a fresh instance: a local engine, so nothing leaves the host
/// until the operator deliberately picks an inference preset.
pub const DEFAULT_PRESET: &str = "ollama";

/// Looks a preset up by id, without a fallback.
pub fn lookup(id: &str) -> Option<&'static TranslationPreset> {
    PRESETS.iter().find(|preset| preset.id == id.trim())
}

/// Looks a preset up by id; unknown ids fall back to the default preset.
pub fn by_id(id: &str) -> &'static TranslationPreset {
    lookup(id).unwrap_or_else(default_preset)
}

/// The preset a fresh instance starts with.
pub fn default_preset() -> &'static TranslationPreset {
    PRESETS
        .iter()
        .find(|preset| preset.id == DEFAULT_PRESET)
        .unwrap_or(&PRESETS[0])
}

/// Host part of an http(s) origin-with-path, for loopback checks.
fn authority_host(endpoint: &str) -> &str {
    let rest = endpoint
        .split_once("://")
        .map_or(endpoint, |(_, rest)| rest);
    let authority = rest.split('/').next().unwrap_or(rest);
    if let Some(stripped) = authority.strip_prefix('[') {
        return stripped.split(']').next().unwrap_or(stripped);
    }
    authority.split(':').next().unwrap_or(authority)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_preset_is_addressable_and_well_formed() {
        for preset in PRESETS {
            assert_eq!(by_id(preset.id).id, preset.id);
            assert!(!preset.label.is_empty());
            assert!(!preset.model_hint.is_empty());
            match preset.family {
                EngineFamily::Inference => assert!(matches!(
                    preset.protocol,
                    Protocol::OpenAiChat | Protocol::GoogleGenerate
                )),
                EngineFamily::Local => assert!(matches!(
                    preset.protocol,
                    Protocol::OpenAiChat | Protocol::LibreTranslate
                )),
            }
        }
        assert_eq!(by_id("no-such-preset").id, DEFAULT_PRESET);
        assert_eq!(by_id("  gemini ").id, "gemini");
    }

    #[test]
    fn preset_families_split_inference_from_local() {
        for id in [
            "nano-gpt",
            "opencode",
            "gemini",
            "claude",
            "openrouter",
            "custom-openai",
        ] {
            assert_eq!(by_id(id).family, EngineFamily::Inference, "{id}");
        }
        for id in ["ollama", "llamacpp", "libretranslate"] {
            assert_eq!(by_id(id).family, EngineFamily::Local, "{id}");
        }
        assert!(by_id("gemini").is_remote_by_default());
        assert!(!by_id("ollama").is_remote_by_default());
        assert_eq!(authority_host("http://[::1]:11434/v1"), "::1");
        assert_eq!(
            authority_host("https://nano-gpt.com/api/v1"),
            "nano-gpt.com"
        );
    }

    #[test]
    fn default_preset_is_local() {
        assert_eq!(default_preset().id, DEFAULT_PRESET);
        assert_eq!(default_preset().family, EngineFamily::Local);
        assert!(!default_preset().key_required);
    }

    #[test]
    fn endpoint_visibility_matches_provider_type() {
        for id in ["custom-openai", "ollama", "llamacpp", "libretranslate"] {
            assert!(by_id(id).shows_endpoint(), "{id}");
        }
        for id in ["nano-gpt", "opencode", "gemini", "claude", "openrouter"] {
            assert!(!by_id(id).shows_endpoint(), "{id}");
        }
    }
}
