//! Server-rendered HTML: pages, escaping and sanitization.
//!
//! Author content is untrusted. It is sanitized with `ammonia` (strict
//! tag/attribute allowlist, http/https URLs, forced `noopener noreferrer`)
//! before being rendered into the reader's `#chapters` container, matching
//! AO3's own `sanitize_field` model.
//!
//! Segment renderers live in submodules; the shared skeleton and date helpers
//! live in `chrome`. `escape` and `sanitize` stay here because every renderer
//! needs them.

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};

use crate::ao3::parse::{SpaceMode, percent_encode};

/// Embedded static assets: `nix build` stays a self-contained single binary.
pub const AO3_CSS: &str = include_str!("assets/ao3.css");
pub const UI_JS: &str = include_str!("assets/ui.js");
pub const READER_JS: &str = include_str!("assets/reader.js");

/// Stable FNV-1a content fingerprint used for `?v=` cache-busting on static assets.
const fn fnv1a_64(bytes: &[u8]) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    let mut idx = 0;
    while idx < bytes.len() {
        hash ^= bytes[idx] as u64;
        hash = hash.wrapping_mul(0x0100_0000_01b3);
        idx += 1;
    }
    hash
}

pub(crate) const AO3_CSS_HASH: u64 = fnv1a_64(AO3_CSS.as_bytes());
pub(crate) const UI_JS_HASH: u64 = fnv1a_64(UI_JS.as_bytes());
pub(crate) const READER_JS_HASH: u64 = fnv1a_64(READER_JS.as_bytes());

mod about;
mod audit;
mod blurb;
mod bookmark_write;
mod browse;
mod chapters;
mod chrome;
mod comment_write;
mod components;
mod compose;
mod dashboard;
mod diagnostics;
mod edit_work;
mod fandoms;
mod history;
mod home;
mod icons;
mod library;
mod lists;
mod my_works;
mod not_cached;
mod pagination;
mod search;
mod session;
mod tag_search;
mod themes;
mod translation;
mod work;

pub use about::about_page;
pub use audit::{audit_page, challenge_error_page, confirm_page, error_page};
pub use bookmark_write::bookmark_edit_page;
pub use browse::{browse_page, filter_from};
pub use chapters::{chapter_confirm_page, chapter_editor_page, chapter_manager_page};
pub use chrome::{NavSection, PageContext, SolverSummary};
pub use comment_write::comment_editor_page;
pub use compose::{compose_page, confirm_work_page};
pub use dashboard::{DashboardLive, dashboard_page};
pub use diagnostics::{DiagnosticsView, TranslationDiagnostics, diagnostics_page};
pub use edit_work::{confirm_edit_page, edit_work_page};
pub use fandoms::{fandoms_page, live_media_page, live_medium_fandoms_page};
pub use history::history_page;
pub use home::home_page;
pub use library::library_page;
pub use lists::{
    bookmarks_page, live_bookmarks_page, live_readings_page, live_subscriptions_page, reading_page,
    subscriptions_page,
};
pub use my_works::my_works_page;
pub use not_cached::not_cached_page;
pub use pagination::pagination;
pub use search::{TagFilter, live_tag_page, search_challenge_page};
pub use search::{
    filter_from as search_filter_from, live_search_form_page, live_search_results_page,
    search_form_page, search_results_page,
};
pub use session::{PreferencesTab, logout_confirm_page, preferences_tabs, session_page};
pub use tag_search::{live_tag_search_page, tag_search_page};
pub use themes::themes_page;
pub use translation::{TranslationPrefsView, translation_job_page, translation_prefs_page};
pub use work::{ReadContext, TranslationView, WriteGate, chapter_document, read_page};

/// Overall percentage from a within-chapter position.
pub(crate) fn overall_percent(chapter: i64, pct: i64, chapter_count: i64) -> i64 {
    let total = chapter_count.max(1);
    let chapter = chapter.clamp(1, total);
    let pct = pct.clamp(0, 100) as f64 / 100.0;
    (((chapter - 1) as f64 + pct) / total as f64 * 100.0)
        .round()
        .clamp(0.0, 100.0) as i64
}

/// AO3-shaped local tag URL: `/tags/<encoded>/works`.
pub(crate) fn tag_href(tag: &str) -> String {
    format!("/tags/{}/works", percent_encode(tag, SpaceMode::Percent20))
}

/// Minimal HTML text escaping for values interpolated into our own templates.
pub fn escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            _ => out.push(ch),
        }
    }
    out
}

/// Sanitizes AO3-authored HTML for the reader iframe.
pub fn sanitize(html: &str) -> String {
    sanitize_with_policy(html, false, None)
}

/// Sanitizes reader HTML and points cached images at local URLs.
///
/// `images` maps the authored `src` value to the URL the browser should load
/// instead (for example `/images/<sha256>`). Images not in the map keep their
/// remote URL, which is the pre-cache behaviour.
pub(crate) fn sanitize_with_images(html: &str, images: &HashMap<String, String>) -> String {
    sanitize_with_policy(html, false, Some(images))
}

/// EPUB sanitizer that rewrites cached `<img src>` values to relative package
/// paths (`images/<file>`). Unmapped images keep their remote URL and the
/// packager drops them afterwards, so an EPUB never references a remote image.
pub(crate) fn sanitize_for_epub_with_images(
    html: &str,
    images: &HashMap<String, String>,
) -> String {
    sanitize_with_policy(html, true, Some(images))
}

fn sanitize_with_policy(
    html: &str,
    strip_media: bool,
    image_rewrites: Option<&HashMap<String, String>>,
) -> String {
    let schemes: HashSet<&'static str> = HashSet::from(["http", "https"]);
    let mut builder = ammonia::Builder::default();
    builder
        .link_rel(Some("noopener noreferrer"))
        .url_schemes(schemes);
    if strip_media {
        builder.rm_tags(["picture", "source"]);
    }
    if let Some(rewrites) = image_rewrites {
        let rewrites = rewrites.clone();
        builder.attribute_filter(move |element, attribute, value| {
            if element == "img" && attribute == "src" {
                return match rewrites.get(value) {
                    Some(replacement) => Some(Cow::Owned(replacement.clone())),
                    None => Some(Cow::Borrowed(value)),
                };
            }
            Some(Cow::Borrowed(value))
        });
    }
    builder.clean(html).to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn escaping_covers_the_dangerous_characters() {
        assert_eq!(
            escape("<script>alert('x') & \"y\"</script>"),
            "&lt;script&gt;alert(&#39;x&#39;) &amp; &quot;y&quot;&lt;/script&gt;"
        );
    }

    #[test]
    fn sanitizer_strips_scripts_handlers_and_javascript_urls() {
        let dirty = r#"<p>hi<script>alert(1)</script></p><img src=x onerror=alert(1)><a href="javascript:alert(1)">x</a>"#;
        let clean = sanitize(dirty);
        assert!(!clean.contains("<script"));
        assert!(!clean.contains("onerror"));
        assert!(!clean.contains("javascript:"));
        assert!(clean.contains("<p>"));
    }

    #[test]
    fn sanitizer_keeps_formatting_and_links() {
        let clean = sanitize(r#"<p><em>ok</em> <a href="https://example.org">link</a></p>"#);
        assert!(clean.contains("<em>"));
        assert!(clean.contains("https://example.org"));
    }
}
