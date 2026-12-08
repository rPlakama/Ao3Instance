//! Library preferences: save cached works as EPUBs.
//!
//! Mirrors AO3's `<fieldset><legend><dl>` settings pattern. The form's central
//! sentence is "Save cached works as epubs in `<path>`"; the path is the
//! library root, and the directory layout is spelled out underneath.

use std::path::Path;

use super::chrome::{PageContext, layout_with_class};
use super::components::{flash_error, flash_notice};
use super::escape;
use super::session::{PreferencesTab, preferences_tabs};

#[allow(
    clippy::too_many_arguments,
    reason = "server-rendered preferences page with independent state fields"
)]
pub fn library_page(
    ctx: &PageContext,
    enabled: bool,
    root: &Path,
    cached_works: i64,
    image_cache_enabled: bool,
    cached_images: i64,
    image_bytes: i64,
    notice: Option<&str>,
    error: Option<&str>,
) -> String {
    let root = root.to_string_lossy();
    let root = escape(&root);
    let checked = if enabled { " checked" } else { "" };
    let mut body = String::new();
    body.push_str(&preferences_tabs(PreferencesTab::Library));
    body.push_str("<h2 class=\"heading\">Library</h2>");
    body.push_str(&flash_notice(notice));
    body.push_str(&flash_error(error));
    let image_status = if image_cache_enabled {
        format!(
            "Image caching: <strong>on</strong> · {cached_images} image(s) cached ({}). \
             When a work is cached, the images its chapters embed are fetched once in the \
             background, so the reader and the EPUB books can show them offline.",
            format_bytes(image_bytes)
        )
    } else {
        "Image caching is disabled by the operator (<code>AO3I_IMAGE_CACHE=off</code>); \
         books are exported without author images."
            .to_string()
    };
    body.push_str(&format!(
        "<p class=\"note\">Every work you open is already cached in this instance for offline \
         reading. Turning this on also writes each cached work to disk as EPUB books — one file \
         per chapter — under the folder below. It is a local copy only: no request is made to \
         AO3, so it works offline and adds no load upstream.</p>\
         <p class=\"meta\">{image_status}</p>\
         <form class=\"verbose preferences\" method=\"post\" action=\"/session/library\">\
         <fieldset><legend>EPUB library</legend>\
         <dl>\
         <dt><label for=\"epub_root\">Save cached works as epubs in</label></dt>\
         <dd>\
         <input id=\"epub_root\" type=\"text\" name=\"path\" value=\"{root}\" \
         size=\"60\" autocomplete=\"off\" spellcheck=\"false\">\
         <label class=\"check\"><input type=\"checkbox\" name=\"enabled\" value=\"1\"{checked}> \
         Enabled</label>\
         <p class=\"note\">The folder must be an absolute path. Leave it empty to use the \
         instance's own <code>library</code> folder. The setting lives in this instance's \
         local database.</p>\
         <p class=\"note\">Layout: <code>{root}/&lt;work name&gt;/&lt;work name&gt;-chapter-&lt;n&gt;.epub</code>. \
         The work name is the AO3 title made safe for filenames. Each EPUB carries the work \
         metadata (author, tags, language, summary, date), that chapter's text, any author \
         images the image cache holds, and a randomly coloured cover. Images that are still \
         being cached appear in the book on the next export.</p>\
         </dd></dl>\
         <p class=\"submit actions\"><button type=\"submit\">Save library settings</button></p>\
         </fieldset></form>\
         <form class=\"verbose preferences\" method=\"post\" action=\"/session/library/export\">\
         <fieldset><legend>Export now</legend>\
         <p class=\"note\">Runs the same EPUB export over every cached work \
         ({cached_works} currently). Works opened after saving are exported automatically; \
         this button backfills what was cached before.</p>\
         <p class=\"submit actions\"><button type=\"submit\">Export cached works now</button></p>\
         </fieldset></form>"
    ));
    layout_with_class(ctx, "dashboard preferences-library", &body)
}

fn format_bytes(bytes: i64) -> String {
    let bytes = bytes.max(0) as f64;
    if bytes >= 1024.0 * 1024.0 {
        format!("{:.1} MiB", bytes / (1024.0 * 1024.0))
    } else if bytes >= 1024.0 {
        format!("{:.1} KiB", bytes / 1024.0)
    } else {
        format!("{} B", bytes as i64)
    }
}
