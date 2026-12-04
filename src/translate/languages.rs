//! AO3 language names and the language codes translation engines understand.
//!
//! AO3's work page declares a language as a display name (`dd.language`, e.g.
//! `English`), not as a code. The table below is the single source of truth for
//! the target-language picker, the prompt ("translate into ..."), the
//! LibreTranslate code (`pb` for Brazilian Portuguese, `zt` for Traditional
//! Chinese, ...) and the "declared language already is the target" check.
//!
//! It is deliberately curated rather than exhaustive: an AO3 language missing
//! here still works (the declared name is passed to the model and
//! LibreTranslate auto-detects), it just cannot be chosen as a target.

/// One selectable translation target.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Language {
    /// Canonical BCP-47 tag stored in settings and cache keys.
    pub bcp47: &'static str,
    /// English display name (also what prompts use).
    pub english: &'static str,
    /// Native name, shown next to the English one in preferences.
    pub native: &'static str,
    /// LibreTranslate/Argos code when it differs from the primary subtag.
    /// `None` = LibreTranslate cannot target it (the local LLM engines can).
    pub libre: Option<&'static str>,
    /// Spellings AO3 may print for this language (compared case-insensitively).
    pub ao3_names: &'static [&'static str],
}

impl Language {
    /// `Portuguese (Brazil) (pt-BR)` for prompts and status lines.
    pub fn prompt_name(&self) -> String {
        format!("{} ({})", self.english, self.bcp47)
    }

    /// `Portuguese (Brazil) — Português (Brasil)` for the preferences picker.
    pub fn menu_label(&self) -> String {
        format!("{} — {} ({})", self.english, self.native, self.bcp47)
    }

    /// LibreTranslate target code, when the engine supports it.
    pub fn libre_code(&self) -> Option<&'static str> {
        self.libre
    }

    /// Is `declared` (AO3's `dd.language` text) this language?
    pub fn matches_declared(&self, declared: &str) -> bool {
        let declared = normalise(declared);
        if declared.is_empty() {
            return false;
        }
        declared == normalise(self.english)
            || declared == normalise(self.native)
            || self
                .ao3_names
                .iter()
                .any(|name| declared == normalise(name))
    }
}

/// Default target for a fresh instance (changeable in preferences).
pub const DEFAULT_TARGET: &str = "pt-BR";

/// All selectable targets, ordered by English name.
pub const LANGUAGES: &[Language] = &[
    Language {
        bcp47: "af",
        english: "Afrikaans",
        native: "Afrikaans",
        libre: None,
        ao3_names: &["Afrikaans"],
    },
    Language {
        bcp47: "sq",
        english: "Albanian",
        native: "Shqip",
        libre: Some("sq"),
        ao3_names: &["Albanian", "Shqip"],
    },
    Language {
        bcp47: "ar",
        english: "Arabic",
        native: "العربية",
        libre: Some("ar"),
        ao3_names: &["Arabic", "العربية"],
    },
    Language {
        bcp47: "hy",
        english: "Armenian",
        native: "Հայերեն",
        libre: None,
        ao3_names: &["Armenian", "Հայերեն"],
    },
    Language {
        bcp47: "az",
        english: "Azerbaijani",
        native: "Azərbaycanca",
        libre: Some("az"),
        ao3_names: &["Azerbaijani", "Azərbaycanca"],
    },
    Language {
        bcp47: "eu",
        english: "Basque",
        native: "Euskara",
        libre: Some("eu"),
        ao3_names: &["Basque", "Euskara"],
    },
    Language {
        bcp47: "be",
        english: "Belarusian",
        native: "Беларуская",
        libre: None,
        ao3_names: &["Belarusian", "Беларуская"],
    },
    Language {
        bcp47: "bn",
        english: "Bengali",
        native: "বাংলা",
        libre: Some("bn"),
        ao3_names: &["Bengali", "বাংলা"],
    },
    Language {
        bcp47: "bs",
        english: "Bosnian",
        native: "Bosanski",
        libre: None,
        ao3_names: &["Bosnian", "Bosanski"],
    },
    Language {
        bcp47: "bg",
        english: "Bulgarian",
        native: "Български",
        libre: Some("bg"),
        ao3_names: &["Bulgarian", "Български"],
    },
    Language {
        bcp47: "yue",
        english: "Cantonese",
        native: "粵語",
        libre: None,
        ao3_names: &["Cantonese", "粵語", "中文-广东话 粵語"],
    },
    Language {
        bcp47: "ca",
        english: "Catalan",
        native: "Català",
        libre: Some("ca"),
        ao3_names: &["Catalan", "Català"],
    },
    Language {
        bcp47: "zh-CN",
        english: "Chinese (Simplified)",
        native: "简体中文",
        libre: Some("zh"),
        ao3_names: &[
            "Chinese",
            "Chinese (Simplified)",
            "简体中文",
            "中文-普通话 國語",
        ],
    },
    Language {
        bcp47: "zh-TW",
        english: "Chinese (Traditional)",
        native: "繁體中文",
        libre: Some("zt"),
        ao3_names: &["Chinese (Traditional)", "繁體中文", "中文-繁體"],
    },
    Language {
        bcp47: "hr",
        english: "Croatian",
        native: "Hrvatski",
        libre: None,
        ao3_names: &["Croatian", "Hrvatski"],
    },
    Language {
        bcp47: "cs",
        english: "Czech",
        native: "Čeština",
        libre: Some("cs"),
        ao3_names: &["Czech", "Čeština"],
    },
    Language {
        bcp47: "da",
        english: "Danish",
        native: "Dansk",
        libre: Some("da"),
        ao3_names: &["Danish", "Dansk"],
    },
    Language {
        bcp47: "nl",
        english: "Dutch",
        native: "Nederlands",
        libre: Some("nl"),
        ao3_names: &["Dutch", "Nederlands"],
    },
    Language {
        bcp47: "en",
        english: "English",
        native: "English",
        libre: Some("en"),
        ao3_names: &["English"],
    },
    Language {
        bcp47: "eo",
        english: "Esperanto",
        native: "Esperanto",
        libre: Some("eo"),
        ao3_names: &["Esperanto"],
    },
    Language {
        bcp47: "et",
        english: "Estonian",
        native: "Eesti",
        libre: Some("et"),
        ao3_names: &["Estonian", "Eesti"],
    },
    Language {
        bcp47: "fa",
        english: "Persian",
        native: "فارسی",
        libre: Some("fa"),
        ao3_names: &["Persian", "Farsi", "فارسی"],
    },
    Language {
        bcp47: "tl",
        english: "Filipino",
        native: "Filipino",
        libre: Some("tl"),
        ao3_names: &["Filipino", "Tagalog", "Wikang Filipino"],
    },
    Language {
        bcp47: "fi",
        english: "Finnish",
        native: "Suomi",
        libre: Some("fi"),
        ao3_names: &["Finnish", "Suomi"],
    },
    Language {
        bcp47: "fr",
        english: "French",
        native: "Français",
        libre: Some("fr"),
        ao3_names: &["French", "Français"],
    },
    Language {
        bcp47: "gl",
        english: "Galician",
        native: "Galego",
        libre: Some("gl"),
        ao3_names: &["Galician", "Galego"],
    },
    Language {
        bcp47: "ka",
        english: "Georgian",
        native: "ქართული",
        libre: None,
        ao3_names: &["Georgian", "ქართული"],
    },
    Language {
        bcp47: "de",
        english: "German",
        native: "Deutsch",
        libre: Some("de"),
        ao3_names: &["German", "Deutsch"],
    },
    Language {
        bcp47: "el",
        english: "Greek",
        native: "Ελληνικά",
        libre: Some("el"),
        ao3_names: &["Greek", "Ελληνικά"],
    },
    Language {
        bcp47: "he",
        english: "Hebrew",
        native: "עברית",
        libre: Some("he"),
        ao3_names: &["Hebrew", "עברית"],
    },
    Language {
        bcp47: "hi",
        english: "Hindi",
        native: "हिन्दी",
        libre: Some("hi"),
        ao3_names: &["Hindi", "हिन्दी"],
    },
    Language {
        bcp47: "hu",
        english: "Hungarian",
        native: "Magyar",
        libre: Some("hu"),
        ao3_names: &["Hungarian", "Magyar"],
    },
    Language {
        bcp47: "is",
        english: "Icelandic",
        native: "Íslenska",
        libre: None,
        ao3_names: &["Icelandic", "Íslenska"],
    },
    Language {
        bcp47: "id",
        english: "Indonesian",
        native: "Bahasa Indonesia",
        libre: Some("id"),
        ao3_names: &["Indonesian", "Bahasa Indonesia"],
    },
    Language {
        bcp47: "ga",
        english: "Irish",
        native: "Gaeilge",
        libre: Some("ga"),
        ao3_names: &["Irish", "Gaeilge"],
    },
    Language {
        bcp47: "it",
        english: "Italian",
        native: "Italiano",
        libre: Some("it"),
        ao3_names: &["Italian", "Italiano"],
    },
    Language {
        bcp47: "ja",
        english: "Japanese",
        native: "日本語",
        libre: Some("ja"),
        ao3_names: &["Japanese", "日本語"],
    },
    Language {
        bcp47: "kk",
        english: "Kazakh",
        native: "Қазақша",
        libre: None,
        ao3_names: &["Kazakh", "Қазақша"],
    },
    Language {
        bcp47: "km",
        english: "Khmer",
        native: "ខ្មែរ",
        libre: None,
        ao3_names: &["Khmer", "ខ្មែរ"],
    },
    Language {
        bcp47: "ko",
        english: "Korean",
        native: "한국어",
        libre: Some("ko"),
        ao3_names: &["Korean", "한국어"],
    },
    Language {
        bcp47: "ky",
        english: "Kyrgyz",
        native: "Кыргызча",
        libre: Some("ky"),
        ao3_names: &["Kyrgyz", "Кыргызча"],
    },
    Language {
        bcp47: "la",
        english: "Latin",
        native: "Latina",
        libre: None,
        ao3_names: &["Latin", "Latina"],
    },
    Language {
        bcp47: "lv",
        english: "Latvian",
        native: "Latviešu",
        libre: Some("lv"),
        ao3_names: &["Latvian", "Latviešu"],
    },
    Language {
        bcp47: "lt",
        english: "Lithuanian",
        native: "Lietuvių",
        libre: Some("lt"),
        ao3_names: &["Lithuanian", "Lietuvių"],
    },
    Language {
        bcp47: "ms",
        english: "Malay",
        native: "Bahasa Melayu",
        libre: Some("ms"),
        ao3_names: &["Malay", "Bahasa Melayu"],
    },
    Language {
        bcp47: "mk",
        english: "Macedonian",
        native: "Македонски",
        libre: None,
        ao3_names: &["Macedonian", "Македонски"],
    },
    Language {
        bcp47: "mn",
        english: "Mongolian",
        native: "Монгол",
        libre: None,
        ao3_names: &["Mongolian", "Монгол"],
    },
    Language {
        bcp47: "ne",
        english: "Nepali",
        native: "नेपाली",
        libre: None,
        ao3_names: &["Nepali", "नेपाली"],
    },
    Language {
        bcp47: "no",
        english: "Norwegian",
        native: "Norsk",
        libre: Some("nb"),
        ao3_names: &["Norwegian", "Norsk", "Norsk bokmål"],
    },
    Language {
        bcp47: "pl",
        english: "Polish",
        native: "Polski",
        libre: Some("pl"),
        ao3_names: &["Polish", "Polski"],
    },
    Language {
        bcp47: "pt-BR",
        english: "Portuguese (Brazil)",
        native: "Português (Brasil)",
        libre: Some("pb"),
        ao3_names: &[
            "Portuguese (Brazil)",
            "Brazilian Portuguese",
            "Portuguese, Brazilian",
            "Português brasileiro",
            "Português (Brasil)",
        ],
    },
    Language {
        bcp47: "pt-PT",
        english: "Portuguese (Portugal)",
        native: "Português",
        libre: Some("pt"),
        ao3_names: &["Portuguese", "Portuguese (Portugal)", "Português"],
    },
    Language {
        bcp47: "ro",
        english: "Romanian",
        native: "Română",
        libre: Some("ro"),
        ao3_names: &["Romanian", "Română"],
    },
    Language {
        bcp47: "ru",
        english: "Russian",
        native: "Русский",
        libre: Some("ru"),
        ao3_names: &["Russian", "Русский"],
    },
    Language {
        bcp47: "sr",
        english: "Serbian",
        native: "Српски",
        libre: None,
        ao3_names: &["Serbian", "Српски"],
    },
    Language {
        bcp47: "si",
        english: "Sinhala",
        native: "සිංහල",
        libre: None,
        ao3_names: &["Sinhala", "සිංහල"],
    },
    Language {
        bcp47: "sk",
        english: "Slovak",
        native: "Slovenčina",
        libre: Some("sk"),
        ao3_names: &["Slovak", "Slovenčina"],
    },
    Language {
        bcp47: "sl",
        english: "Slovenian",
        native: "Slovenščina",
        libre: Some("sl"),
        ao3_names: &["Slovenian", "Slovenščina"],
    },
    Language {
        bcp47: "so",
        english: "Somali",
        native: "Soomaali",
        libre: None,
        ao3_names: &["Somali", "Soomaali"],
    },
    Language {
        bcp47: "es",
        english: "Spanish",
        native: "Español",
        libre: Some("es"),
        ao3_names: &["Spanish", "Español"],
    },
    Language {
        bcp47: "sw",
        english: "Swahili",
        native: "Kiswahili",
        libre: None,
        ao3_names: &["Swahili", "Kiswahili"],
    },
    Language {
        bcp47: "sv",
        english: "Swedish",
        native: "Svenska",
        libre: Some("sv"),
        ao3_names: &["Swedish", "Svenska"],
    },
    Language {
        bcp47: "ta",
        english: "Tamil",
        native: "தமிழ்",
        libre: None,
        ao3_names: &["Tamil", "தமிழ்"],
    },
    Language {
        bcp47: "tt",
        english: "Tatar",
        native: "Татарча",
        libre: None,
        ao3_names: &["Tatar", "Татарча"],
    },
    Language {
        bcp47: "te",
        english: "Telugu",
        native: "తెలుగు",
        libre: None,
        ao3_names: &["Telugu", "తెలుగు"],
    },
    Language {
        bcp47: "th",
        english: "Thai",
        native: "ไทย",
        libre: Some("th"),
        ao3_names: &["Thai", "ไทย"],
    },
    Language {
        bcp47: "bo",
        english: "Tibetan",
        native: "བོད་ཡིག",
        libre: None,
        ao3_names: &["Tibetan", "བོད་ཡིག"],
    },
    Language {
        bcp47: "tr",
        english: "Turkish",
        native: "Türkçe",
        libre: Some("tr"),
        ao3_names: &["Turkish", "Türkçe"],
    },
    Language {
        bcp47: "uk",
        english: "Ukrainian",
        native: "Українська",
        libre: Some("uk"),
        ao3_names: &["Ukrainian", "Українська"],
    },
    Language {
        bcp47: "ur",
        english: "Urdu",
        native: "اردو",
        libre: Some("ur"),
        ao3_names: &["Urdu", "اردو"],
    },
    Language {
        bcp47: "uz",
        english: "Uzbek",
        native: "Oʻzbekcha",
        libre: None,
        ao3_names: &["Uzbek", "Oʻzbekcha"],
    },
    Language {
        bcp47: "vi",
        english: "Vietnamese",
        native: "Tiếng Việt",
        libre: Some("vi"),
        ao3_names: &["Vietnamese", "Tiếng Việt"],
    },
    Language {
        bcp47: "cy",
        english: "Welsh",
        native: "Cymraeg",
        libre: None,
        ao3_names: &["Welsh", "Cymraeg"],
    },
    Language {
        bcp47: "yi",
        english: "Yiddish",
        native: "ייִדיש",
        libre: None,
        ao3_names: &["Yiddish", "ייִדיש"],
    },
];

/// Looks a language up by canonical tag (case-insensitive).
pub fn by_code(code: &str) -> Option<&'static Language> {
    let code = code.trim();
    LANGUAGES
        .iter()
        .find(|language| language.bcp47.eq_ignore_ascii_case(code))
}

/// The default target (`pt-BR`); always present in the table.
pub fn default_target() -> &'static Language {
    by_code(DEFAULT_TARGET).unwrap_or(&LANGUAGES[0])
}

/// Maps AO3's declared language name to a table entry, when known.
pub fn from_declared(declared: &str) -> Option<&'static Language> {
    LANGUAGES
        .iter()
        .find(|language| language.matches_declared(declared))
}

/// Lowercase, trim and collapse internal whitespace for tolerant comparisons.
fn normalise(text: &str) -> String {
    text.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn table_is_consistent() {
        assert!(!LANGUAGES.is_empty());
        assert_eq!(default_target().bcp47, DEFAULT_TARGET);
        assert_eq!(default_target().libre_code(), Some("pb"));
        for (index, language) in LANGUAGES.iter().enumerate() {
            assert!(!language.bcp47.is_empty(), "{language:?}");
            assert!(!language.english.is_empty(), "{language:?}");
            assert!(!language.native.is_empty(), "{language:?}");
            assert!(
                !language.ao3_names.is_empty(),
                "{} needs a declared-name alias",
                language.bcp47
            );
            for other in &LANGUAGES[index + 1..] {
                assert_ne!(language.bcp47, other.bcp47, "duplicate code");
            }
        }
        let libre: Vec<_> = LANGUAGES
            .iter()
            .filter_map(|language| language.libre)
            .collect();
        let mut unique = libre.clone();
        unique.sort_unstable();
        unique.dedup();
        assert_eq!(unique.len(), libre.len(), "duplicate LibreTranslate code");
    }

    #[test]
    fn declared_names_match_the_table() {
        assert_eq!(from_declared("English").map(|l| l.bcp47), Some("en"));
        assert_eq!(
            from_declared("Português brasileiro").map(|l| l.bcp47),
            Some("pt-BR")
        );
        assert_eq!(
            from_declared("portuguese, brazilian").map(|l| l.bcp47),
            Some("pt-BR")
        );
        assert_eq!(from_declared("  French ").map(|l| l.bcp47), Some("fr"));
        assert_eq!(from_declared("Klingon"), None);
        assert_eq!(from_declared(""), None);
        assert!(
            by_code("PT-br").is_some_and(|l| l.bcp47 == "pt-BR"),
            "codes are case-insensitive"
        );
        assert!(by_code("xx").is_none());
    }

    #[test]
    fn language_labels_are_readable() {
        let pt = by_code("pt-BR").unwrap_or_else(default_target);
        assert_eq!(pt.prompt_name(), "Portuguese (Brazil) (pt-BR)");
        assert!(pt.menu_label().contains("Português (Brasil)"));
        assert!(pt.matches_declared("Portuguese (Brazil)"));
        assert!(!pt.matches_declared("Portuguese (Portugal)"));
        assert_eq!(by_code("zh-TW").and_then(Language::libre_code), Some("zt"));
        assert_eq!(by_code("no").and_then(Language::libre_code), Some("nb"));
    }
}
