//! EPUB 3 package assembly for one chapter.
//!
//! Every cached chapter becomes its own small book: a cover, a title page with
//! the work metadata, the chapter XHTML, a navigation document and an OPF
//! package. Metadata mirrors what AO3 shows on the work page (title, every
//! creator, language, summary, rating and tags, publication date, source URL).
//!
//! Author HTML is untrusted. It goes through the same `ammonia` allowlist as
//! the web reader. `<img>` elements are embedded only when the image cache has
//! their bytes; uncached remote images are dropped (EPUB requires resources
//! inside the container), so every generated book is self-contained.

use std::collections::HashMap;
use std::time::{SystemTime, UNIX_EPOCH};

use crate::render;
use crate::store::{StoredChapter, StoredWork};
use crate::time::format_rfc3339;
use crate::translate::languages;

use super::EmbeddedImage;
use super::cover::random_cover;
use super::zip::{Entry, store_archive};

/// Builds one chapter's EPUB file.
pub(super) fn chapter_epub(
    work: &StoredWork,
    chapter: &StoredChapter,
    modified: i64,
    images: &HashMap<String, EmbeddedImage>,
) -> Vec<u8> {
    let language = language_tag(work.language.as_deref());
    let chapter_title = chapter_heading(chapter);
    let book_title = if work.chapter_count <= 1 {
        work.title.clone()
    } else {
        format!("{} — {chapter_title}", work.title)
    };
    let cover = random_cover(cover_seed(&work.ao3_id, chapter.idx));
    let chapter_href = format!("chapter-{}.xhtml", chapter.idx);

    let container = container_xml();
    let nav = nav_xhtml(&language, &book_title, &chapter_title, &chapter_href);
    let style = STYLE;
    let cover_page = cover_xhtml(&language);
    let title_page = titlepage_xhtml(work, chapter, &language);
    let chapter_page = chapter_xhtml(work, chapter, &language, &chapter_title, images);
    let used_images = used_images(&chapter_page, images);
    let opf = package_opf(
        work,
        chapter,
        &language,
        modified,
        &book_title,
        &chapter_href,
        &used_images,
    );
    let chapter_entry = format!("OEBPS/{chapter_href}");
    let image_entries: Vec<(String, &[u8])> = used_images
        .iter()
        .map(|image| {
            (
                format!("OEBPS/images/{}", image.file_name()),
                image.bytes.as_slice(),
            )
        })
        .collect();

    let mut entries = vec![
        Entry {
            name: "mimetype",
            data: b"application/epub+zip",
        },
        Entry {
            name: "META-INF/container.xml",
            data: container.as_bytes(),
        },
        Entry {
            name: "OEBPS/content.opf",
            data: opf.as_bytes(),
        },
        Entry {
            name: "OEBPS/nav.xhtml",
            data: nav.as_bytes(),
        },
        Entry {
            name: "OEBPS/style.css",
            data: style.as_bytes(),
        },
        Entry {
            name: "OEBPS/cover.xhtml",
            data: cover_page.as_bytes(),
        },
        Entry {
            name: "OEBPS/titlepage.xhtml",
            data: title_page.as_bytes(),
        },
        Entry {
            name: &chapter_entry,
            data: chapter_page.as_bytes(),
        },
        Entry {
            name: "OEBPS/images/cover.png",
            data: &cover,
        },
    ];
    for (name, data) in &image_entries {
        entries.push(Entry { name, data });
    }
    store_archive(&entries)
}

/// Which of the provided images the generated chapter XHTML actually uses.
fn used_images<'a>(
    chapter_page: &str,
    images: &'a HashMap<String, EmbeddedImage>,
) -> Vec<&'a EmbeddedImage> {
    let by_name: HashMap<String, &EmbeddedImage> = images
        .values()
        .map(|image| (image.file_name(), image))
        .collect();
    let prefix = "src=\"images/";
    let mut used = Vec::new();
    let mut seen = std::collections::HashSet::new();
    let mut rest = chapter_page;
    while let Some(open) = rest.find(prefix) {
        rest = &rest[open + prefix.len()..];
        let Some(end) = rest.find('"') else {
            break;
        };
        let name = &rest[..end];
        if seen.insert(name.to_string())
            && let Some(image) = by_name.get(name)
        {
            used.push(*image);
        }
        rest = &rest[end..];
    }
    used
}

fn container_xml() -> String {
    "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
     <container version=\"1.0\" xmlns=\"urn:oasis:names:tc:opendocument:xmlns:container\">\
     <rootfiles><rootfile full-path=\"OEBPS/content.opf\" \
     media-type=\"application/oebps-package+xml\"/></rootfiles></container>"
        .to_string()
}

fn cover_xhtml(language: &str) -> String {
    xhtml_document(
        language,
        "Cover",
        "cover-page",
        "<div class=\"cover\"><img src=\"images/cover.png\" alt=\"Cover\"/></div>",
    )
}

fn titlepage_xhtml(work: &StoredWork, chapter: &StoredChapter, language: &str) -> String {
    let mut body = String::from("<section epub:type=\"titlepage\" class=\"titlepage\">");
    body.push_str(&format!(
        "<h1 class=\"work-title\">{}</h1>",
        xml(&work.title)
    ));
    if !work.authors.is_empty() {
        body.push_str(&format!(
            "<p class=\"byline\">by {}</p>",
            work.authors
                .iter()
                .map(|author| xml(author))
                .collect::<Vec<_>>()
                .join(", ")
        ));
    }

    let mut facts = Vec::new();
    if let Some(rating) = work
        .rating
        .as_deref()
        .filter(|value| !value.trim().is_empty())
    {
        facts.push(format!("Rating: {}", xml(rating)));
    }
    if let Some(language) = work
        .language
        .as_deref()
        .filter(|value| !value.trim().is_empty())
    {
        facts.push(format!("Language: {}", xml(language)));
    }
    if work.chapter_count > 0 {
        facts.push(format!("Chapters: {}", work.chapter_count));
    }
    if let Some(words) = work.word_count {
        facts.push(format!("Words: {}", crate::time::format_count(words)));
    }
    if let Some(published) = work
        .published_at
        .as_deref()
        .filter(|value| !value.trim().is_empty())
    {
        facts.push(format!("Published: {}", xml(published)));
    }
    if !facts.is_empty() {
        body.push_str(&format!("<p class=\"facts\">{}</p>", facts.join(" · ")));
    }

    if let Some(summary) = work
        .summary
        .as_deref()
        .filter(|summary| !summary.trim().is_empty())
    {
        body.push_str(&format!(
            "<div class=\"summary\"><h2>Summary</h2><div class=\"userstuff\">{}</div></div>",
            xhtml_fragment(summary, &HashMap::new())
        ));
    }

    let tags = all_tags(work);
    if !tags.is_empty() {
        body.push_str("<div class=\"tags\"><h2>Tags</h2><ul>");
        for tag in tags {
            body.push_str(&format!("<li>{}</li>", xml(&tag)));
        }
        body.push_str("</ul></div>");
    }

    body.push_str(&format!(
        "<p class=\"chapter\">This book contains {}.</p>",
        xml(&chapter_heading(chapter)),
    ));
    body.push_str(&format!(
        "<p class=\"source\"><a href=\"{}\">Read this work on AO3</a></p>",
        work_url(&work.ao3_id)
    ));
    body.push_str(
        "<p class=\"cached\">Cached and converted to EPUB by AO3Instance. \
         This copy is for the reader's own offline library.</p>",
    );
    body.push_str("</section>");
    xhtml_document(language, &work.title, "title-page", &body)
}

fn chapter_xhtml(
    work: &StoredWork,
    chapter: &StoredChapter,
    language: &str,
    chapter_title: &str,
    images: &HashMap<String, EmbeddedImage>,
) -> String {
    let mut body = String::from("<section epub:type=\"chapter\" class=\"chapter\">");
    body.push_str(&format!(
        "<header><p class=\"work-title\">{}</p><h1>{}</h1></header>",
        xml(&work.title),
        xml(chapter_title)
    ));
    body.push_str("<div class=\"userstuff\">");
    body.push_str(&xhtml_fragment(&chapter.body_html, images));
    body.push_str("</div>");
    if let Some(notes) = chapter
        .notes_html
        .as_deref()
        .filter(|notes| !notes.trim().is_empty())
    {
        body.push_str(&format!(
            "<aside epub:type=\"endnotes\" class=\"notes\"><h2>Notes</h2>\
             <div class=\"userstuff\">{}</div></aside>",
            xhtml_fragment(notes, images)
        ));
    }
    body.push_str("</section>");
    xhtml_document(language, chapter_title, "chapter-page", &body)
}

fn nav_xhtml(language: &str, book_title: &str, chapter_title: &str, chapter_href: &str) -> String {
    let body = format!(
        "<nav epub:type=\"toc\" id=\"toc\"><h1>{}</h1><ol>\
         <li><a href=\"cover.xhtml\">Cover</a></li>\
         <li><a href=\"titlepage.xhtml\">Title Page</a></li>\
         <li><a href=\"{}\">{}</a></li></ol></nav>",
        xml(book_title),
        chapter_href,
        xml(chapter_title)
    );
    xhtml_document(language, book_title, "nav-page", &body)
}

fn package_opf(
    work: &StoredWork,
    chapter: &StoredChapter,
    language: &str,
    modified: i64,
    book_title: &str,
    chapter_href: &str,
    images: &[&EmbeddedImage],
) -> String {
    let mut metadata = String::new();
    metadata.push_str(&format!(
        "<dc:identifier id=\"pub-id\">urn:ao3:work:{id}:chapter:{idx}</dc:identifier>",
        id = xml(&work.ao3_id),
        idx = chapter.idx
    ));
    metadata.push_str(&format!(
        "<dc:title id=\"title\">{}</dc:title>\
         <meta refines=\"#title\" property=\"title-type\">main</meta>",
        xml(book_title)
    ));
    let authors: Vec<String> = if work.authors.is_empty() {
        vec!["Anonymous".to_string()]
    } else {
        work.authors.clone()
    };
    for (index, author) in authors.iter().enumerate() {
        let id = format!("creator-{}", index + 1);
        metadata.push_str(&format!(
            "<dc:creator id=\"{id}\">{}</dc:creator>\
             <meta refines=\"#{id}\" property=\"role\" scheme=\"marc:relators\">aut</meta>\
             <meta refines=\"#{id}\" property=\"display-seq\">{}</meta>",
            xml(author),
            index + 1
        ));
    }
    metadata.push_str(&format!("<dc:language>{}</dc:language>", xml(language)));
    metadata.push_str("<dc:publisher>AO3Instance</dc:publisher>");
    metadata.push_str(&format!(
        "<dc:source>{}</dc:source>",
        work_url(&work.ao3_id)
    ));
    if let Some(published) = work
        .published_at
        .as_deref()
        .map(str::trim)
        .filter(|value| looks_like_date(value))
    {
        metadata.push_str(&format!("<dc:date>{}</dc:date>", xml(published)));
    }
    if let Some(summary) = work
        .summary
        .as_deref()
        .filter(|summary| !summary.trim().is_empty())
    {
        let text = plain_text(summary);
        if !text.is_empty() {
            metadata.push_str(&format!("<dc:description>{}</dc:description>", xml(&text)));
        }
    }
    for subject in all_tags(work) {
        metadata.push_str(&format!("<dc:subject>{}</dc:subject>", xml(&subject)));
    }
    metadata.push_str(&format!(
        "<meta property=\"dcterms:modified\">{}</meta>",
        format_rfc3339(modified)
    ));
    let image_manifest: String = images
        .iter()
        .enumerate()
        .map(|(index, image)| {
            format!(
                "<item id=\"img-{}\" href=\"images/{}\" media-type=\"{}\" />",
                index + 1,
                image.file_name(),
                xml(&image.media_type)
            )
        })
        .collect();

    format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
         <package xmlns=\"http://www.idpf.org/2007/opf\" version=\"3.0\" \
         unique-identifier=\"pub-id\" xml:lang=\"{language}\">\
         <metadata xmlns:dc=\"http://purl.org/dc/elements/1.1/\">{metadata}</metadata>\
         <manifest>\
         <item id=\"cover-image\" href=\"images/cover.png\" media-type=\"image/png\" \
         properties=\"cover-image\"/>\
         <item id=\"cover\" href=\"cover.xhtml\" media-type=\"application/xhtml+xml\"/>\
         <item id=\"titlepage\" href=\"titlepage.xhtml\" media-type=\"application/xhtml+xml\"/>\
         <item id=\"chapter\" href=\"{chapter_href}\" media-type=\"application/xhtml+xml\"/>\
         <item id=\"nav\" href=\"nav.xhtml\" media-type=\"application/xhtml+xml\" properties=\"nav\"/>\
         <item id=\"style\" href=\"style.css\" media-type=\"text/css\"/>\
         {image_manifest}</manifest>\
         <spine>\
         <itemref idref=\"cover\"/>\
         <itemref idref=\"titlepage\"/>\
         <itemref idref=\"chapter\"/>\
         </spine>\
         </package>"
    )
}

fn xhtml_document(language: &str, title: &str, body_class: &str, body: &str) -> String {
    format!(
        "<?xml version=\"1.0\" encoding=\"utf-8\"?>\n\
         <!DOCTYPE html>\
         <html xmlns=\"http://www.w3.org/1999/xhtml\" \
         xmlns:epub=\"http://www.idpf.org/2007/ops\" xml:lang=\"{language}\" lang=\"{language}\">\
         <head><meta charset=\"utf-8\"/><title>{title}</title>\
         <link rel=\"stylesheet\" type=\"text/css\" href=\"style.css\"/></head>\
         <body class=\"{body_class}\">{body}</body></html>"
    )
}

/// Sanitizes author HTML, embeds cached images and turns it into XHTML.
fn xhtml_fragment(html: &str, images: &HashMap<String, EmbeddedImage>) -> String {
    let rewrites: HashMap<String, String> = images
        .iter()
        .map(|(raw, image)| (raw.clone(), format!("images/{}", image.file_name())))
        .collect();
    let sanitized = render::sanitize_for_epub_with_images(html, &rewrites);
    let without_remote = drop_unembedded_images(&strip_invalid_xml_chars(&sanitized));
    to_xhtml(&without_remote)
}

/// Drops `<img>` elements whose `src` was not rewritten to a packaged image.
///
/// After [`render::sanitize_for_epub_with_images`] every cached image points at
/// `images/<file>` while uncached ones keep their remote URL. EPUB objects must
/// live in the container, so the latter are removed here (the web reader keeps
/// them as remote fallbacks).
fn drop_unembedded_images(html: &str) -> String {
    let mut out = String::with_capacity(html.len());
    let mut rest = html;
    while let Some(open) = rest.find('<') {
        out.push_str(&rest[..open]);
        let after = &rest[open..];
        if let Some(comment_end) = after.strip_prefix("<!--")
            && let Some(end) = comment_end.find("-->")
        {
            let end = open + 4 + end + 3;
            out.push_str(&rest[open..end]);
            rest = &rest[end..];
            continue;
        }
        let Some(close) = tag_end(after.as_bytes()) else {
            out.push_str(after);
            rest = "";
            break;
        };
        let tag = &after[..=close];
        if tag_name(tag) == "img"
            && !attribute_value(tag, "src").is_some_and(|src| src.starts_with("images/"))
        {
            rest = &after[close + 1..];
            continue;
        }
        out.push_str(tag);
        rest = &after[close + 1..];
    }
    out.push_str(rest);
    out
}

/// Lower-cased element name of one tag slice (`<img ...>` → `img`).
fn tag_name(tag: &str) -> String {
    tag.trim_start_matches('<')
        .trim_start_matches('/')
        .chars()
        .take_while(|ch| ch.is_ascii_alphanumeric())
        .collect::<String>()
        .to_ascii_lowercase()
}

/// Value of one attribute in a serialized HTML tag (`src="…"` → `…`).
fn attribute_value<'a>(tag: &'a str, wanted: &str) -> Option<&'a str> {
    let bytes = tag.as_bytes();
    let mut at = 1; // after '<'
    while at < bytes.len()
        && !bytes[at].is_ascii_whitespace()
        && bytes[at] != b'>'
        && bytes[at] != b'/'
    {
        at += 1;
    }
    while at < bytes.len() {
        while at < bytes.len() && (bytes[at].is_ascii_whitespace() || bytes[at] == b'/') {
            at += 1;
        }
        if at >= bytes.len() || bytes[at] == b'>' {
            break;
        }
        let name_start = at;
        while at < bytes.len()
            && !bytes[at].is_ascii_whitespace()
            && bytes[at] != b'='
            && bytes[at] != b'>'
            && bytes[at] != b'/'
        {
            at += 1;
        }
        let name = &tag[name_start..at];
        while at < bytes.len() && bytes[at].is_ascii_whitespace() {
            at += 1;
        }
        if at >= bytes.len() || bytes[at] != b'=' {
            if name.eq_ignore_ascii_case(wanted) {
                return Some("");
            }
            continue;
        }
        at += 1;
        while at < bytes.len() && bytes[at].is_ascii_whitespace() {
            at += 1;
        }
        if at >= bytes.len() {
            break;
        }
        let quote = bytes[at];
        if quote == b'"' || quote == b'\'' {
            at += 1;
            let value_start = at;
            while at < bytes.len() && bytes[at] != quote {
                at += 1;
            }
            let value = &tag[value_start..at];
            if at < bytes.len() {
                at += 1;
            }
            if name.eq_ignore_ascii_case(wanted) {
                return Some(value);
            }
        } else {
            let value_start = at;
            while at < bytes.len() && !bytes[at].is_ascii_whitespace() && bytes[at] != b'>' {
                at += 1;
            }
            if name.eq_ignore_ascii_case(wanted) {
                return Some(&tag[value_start..at]);
            }
        }
    }
    None
}

/// Converts the HTML5 serialization `ammonia` produces into XHTML.
///
/// `html5ever` writes void elements as `<br>` and non-breaking spaces as the
/// named entity `&nbsp;`; XML allows neither. Everything else it escapes
/// (`&amp;`, `&lt;`, `&gt;`, `&quot;`, `&#39;`) is already valid.
fn to_xhtml(html: &str) -> String {
    let void = [
        "area", "base", "br", "col", "embed", "hr", "img", "input", "link", "meta", "param",
        "source", "track", "wbr",
    ];
    let mut out = String::with_capacity(html.len() + 16);
    let mut rest = html;
    while let Some(open) = rest.find('<') {
        out.push_str(&rest[..open]);
        let after = &rest[open..];
        // A comment can contain `>`; copy it through untouched.
        if let Some(comment_end) = after.strip_prefix("<!--")
            && let Some(end) = comment_end.find("-->")
        {
            let end = open + 4 + end + 3;
            out.push_str(&rest[open..end]);
            rest = &rest[end..];
            continue;
        }
        let Some(close) = tag_end(after.as_bytes()) else {
            out.push_str(after);
            rest = "";
            break;
        };
        let tag = &after[..=close];
        let name = tag_name(tag);
        if !tag.starts_with("</") && void.contains(&name.as_str()) && !tag.ends_with("/>") {
            out.push_str(&tag[..tag.len() - 1]);
            out.push_str(" />");
        } else {
            out.push_str(tag);
        }
        rest = &after[close + 1..];
    }
    out.push_str(rest);
    out.replace("&nbsp;", "&#160;")
}

/// Finds the `>` that closes a tag, skipping `>` inside quoted attributes.
///
/// XML allows a bare `>` in an attribute value (`<hr title="a > b">`), so a
/// byte-positioned `find('>')` could close the tag early and misplace the
/// XHTML self-closing slash on a void element.
fn tag_end(bytes: &[u8]) -> Option<usize> {
    let mut index = 1; // bytes[0] is '<'
    let mut quote: Option<u8> = None;
    while index < bytes.len() {
        let byte = bytes[index];
        match quote {
            Some(open) => {
                if byte == open {
                    quote = None;
                }
            }
            None => match byte {
                b'"' | b'\'' => quote = Some(byte),
                b'>' => return Some(index),
                _ => {}
            },
        }
        index += 1;
    }
    None
}

fn strip_invalid_xml_chars(text: &str) -> String {
    text.chars().filter(|ch| is_xml_char(*ch)).collect()
}

fn is_xml_char(ch: char) -> bool {
    matches!(ch, '\t' | '\n' | '\r')
        || ('\u{20}'..='\u{D7FF}').contains(&ch)
        || ('\u{E000}'..='\u{FFFD}').contains(&ch)
        || ch >= '\u{10000}'
}

/// XML-escapes text and drops characters XML cannot carry at all.
fn xml(text: &str) -> String {
    render::escape(&strip_invalid_xml_chars(text))
}

/// Text-only version of an HTML fragment, for `dc:description`.
fn plain_text(html: &str) -> String {
    let document = scraper::Html::parse_fragment(html);
    let joined = document.root_element().text().collect::<Vec<_>>().join(" ");
    let mut text = crate::ao3::html::collapse_whitespace(&joined);
    // Joining separate text nodes inserts a space before punctuation that was
    // its own node (`<b>maps</b>.`); tidy that for the OPF description.
    for punctuation in [".", ",", ";", ":", "!", "?"] {
        text = text.replace(&format!(" {punctuation}"), punctuation);
    }
    text
}

fn all_tags(work: &StoredWork) -> Vec<String> {
    let mut tags = Vec::new();
    let mut seen = std::collections::HashSet::new();
    let mut add = |tag: &str| {
        let tag = tag.trim();
        if !tag.is_empty() && seen.insert(tag.to_string()) {
            tags.push(tag.to_string());
        }
    };
    if let Some(rating) = work.rating.as_deref() {
        add(rating);
    }
    for group in [
        &work.tags.warnings,
        &work.tags.categories,
        &work.tags.fandoms,
        &work.tags.relationships,
        &work.tags.characters,
        &work.tags.additional,
    ] {
        for tag in group {
            add(tag);
        }
    }
    tags
}

fn chapter_heading(chapter: &StoredChapter) -> String {
    let title = chapter
        .title
        .as_deref()
        .map(str::trim)
        .filter(|title| !title.is_empty());
    match title {
        Some(title) => format!("Chapter {}: {title}", chapter.idx),
        None => format!("Chapter {}", chapter.idx),
    }
}

fn work_url(ao3_id: &str) -> String {
    format!(
        "{}/works/{}",
        crate::consts::BASE_URL,
        crate::ao3::parse::percent_encode(ao3_id, crate::ao3::parse::SpaceMode::Percent20)
    )
}

/// AO3 language names → BCP-47, with a minimal fallback for already-tagged values.
fn language_tag(declared: Option<&str>) -> String {
    let Some(declared) = declared.map(str::trim).filter(|value| !value.is_empty()) else {
        return "und".to_string();
    };
    if let Some(language) = languages::from_declared(declared) {
        return language.bcp47.to_string();
    }
    if looks_like_bcp47(declared) {
        return declared.to_string();
    }
    "und".to_string()
}

fn looks_like_bcp47(value: &str) -> bool {
    let mut parts = value.split('-');
    let Some(primary) = parts.next() else {
        return false;
    };
    (2..=3).contains(&primary.len())
        && primary.chars().all(|ch| ch.is_ascii_alphabetic())
        && parts.all(|part| {
            (1..=8).contains(&part.len()) && part.chars().all(|ch| ch.is_ascii_alphanumeric())
        })
}

fn looks_like_date(value: &str) -> bool {
    let bytes = value.as_bytes();
    bytes.len() == 10
        && bytes[4] == b'-'
        && bytes[7] == b'-'
        && bytes
            .iter()
            .enumerate()
            .all(|(index, byte)| index == 4 || index == 7 || byte.is_ascii_digit())
}

/// Random-but-reproducible colour seed: clock plus work/chapter identity.
fn cover_seed(ao3_id: &str, chapter_idx: i64) -> u64 {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos() as u64)
        .unwrap_or(0);
    let mut hash = 0xcbf2_9ce4_8422_2325u64;
    for byte in ao3_id.bytes().chain(chapter_idx.to_string().bytes()) {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    hash ^ nanos.rotate_left(17)
}

const STYLE: &str = r#"html, body { margin: 0; padding: 0; }
body { font-family: Georgia, "Times New Roman", serif; line-height: 1.5; color: #222; }
.cover-page { margin: 0; padding: 0; text-align: center; }
.cover img { max-width: 100%; max-height: 100vh; }
.title-page, .chapter-page { padding: 1.2em 1.5em 2em; }
.work-title { font-size: 1em; letter-spacing: 0.04em; text-transform: uppercase; color: #666; margin: 0 0 0.4em; }
.titlepage .work-title { font-size: 1.8em; text-transform: none; letter-spacing: 0; color: #222; margin-top: 1em; }
.byline { font-style: italic; margin: 0 0 1em; }
.facts { font-size: 0.9em; color: #555; }
h1 { font-size: 1.5em; line-height: 1.3; margin: 0 0 1em; }
h2 { font-size: 1.15em; margin: 1.4em 0 0.5em; border-bottom: 1px solid #ddd; }
.userstuff p { margin: 0 0 1em; }
.userstuff hr { width: 33%; margin: 1.2em auto; border: 0; border-top: 1px solid #999; }
.userstuff img { max-width: 100%; height: auto; }
.notes { margin-top: 2em; font-size: 0.92em; color: #444; }
.notes .userstuff { border-left: 2px solid #bbb; padding-left: 1em; }
.tags ul { list-style: none; padding: 0; }
.tags li { display: inline; }
.tags li + li::before { content: " · "; }
.source, .cached { font-size: 0.85em; color: #666; margin-top: 2em; }
a { color: #900; text-decoration: none; }
"#;

#[cfg(test)]
mod tests;
