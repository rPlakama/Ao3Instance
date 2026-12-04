//! Sanitized-HTML segmentation for translation.
//!
//! AO3 chapter bodies are sanitized with an allowlist (`render::sanitize`)
//! before they reach this module, so the tokenizer only needs to cope with a
//! small, well-formed subset of HTML. Two operations matter:
//!
//! * [`blocks`] partitions the document into top-level balanced fragments whose
//!   concatenation is byte-identical to the input. Each fragment is one
//!   translation unit, which keeps `<p>`, `<blockquote>` and list structure.
//! * [`text_of`] returns the visible text (entities decoded), used for the
//!   sanity checks and the plain-text fallback.
//!
//! The translated fragment is sanitized again by the renderer, so a provider
//! that invents markup cannot inject anything.

use crate::error::{Error, Result};

const VOID_ELEMENTS: &[&str] = &[
    "area", "base", "br", "col", "embed", "hr", "img", "input", "link", "meta", "param", "source",
    "track", "wbr",
];

const BLOCK_ELEMENTS: &[&str] = &[
    "address",
    "article",
    "aside",
    "blockquote",
    "dd",
    "details",
    "div",
    "dl",
    "dt",
    "fieldset",
    "figcaption",
    "figure",
    "footer",
    "form",
    "h1",
    "h2",
    "h3",
    "h4",
    "h5",
    "h6",
    "header",
    "hr",
    "li",
    "main",
    "nav",
    "ol",
    "p",
    "pre",
    "section",
    "summary",
    "table",
    "tbody",
    "td",
    "tfoot",
    "th",
    "thead",
    "tr",
    "ul",
];

#[derive(Debug, Clone, PartialEq, Eq)]
enum Token {
    Text(String),
    Start {
        name: String,
        raw: String,
        self_closing: bool,
    },
    End {
        name: String,
        raw: String,
    },
    Comment(String),
    Declaration(String),
}

/// Partitions sanitized HTML into top-level balanced blocks.
///
/// The concatenation of the returned strings equals the input. A document with
/// only inline content yields a single block; whitespace between blocks stays
/// attached to the following block so no empty units are produced.
pub fn blocks(html: &str) -> Vec<String> {
    if html.is_empty() {
        return Vec::new();
    }
    let tokens = tokenize(html);
    let mut parts: Vec<String> = Vec::new();
    let mut current = String::new();
    let mut depth: usize = 0;

    for token in tokens {
        match &token {
            Token::Start {
                name,
                raw,
                self_closing,
            } => {
                if depth == 0 && is_block(name) && has_visible_text(&current) {
                    push_block(&mut parts, &mut current);
                }
                current.push_str(raw);
                if *self_closing || is_void(name) {
                    if depth == 0 && is_block(name) {
                        push_block(&mut parts, &mut current);
                    }
                } else {
                    depth += 1;
                }
            }
            Token::End { name, raw } => {
                current.push_str(raw);
                if !is_void(name) {
                    depth = depth.saturating_sub(1);
                }
                if depth == 0 && is_block(name) {
                    push_block(&mut parts, &mut current);
                }
            }
            Token::Comment(raw) | Token::Declaration(raw) | Token::Text(raw) => {
                current.push_str(raw);
            }
        }
    }
    if !current.is_empty() {
        if parts.is_empty() || has_visible_text(&current) {
            push_block(&mut parts, &mut current);
        } else if let Some(last) = parts.last_mut() {
            // Trailing whitespace/comments belong to the previous block so the
            // concatenation invariant survives without empty units.
            last.push_str(&current);
        }
    }
    parts
}

fn push_block(parts: &mut Vec<String>, current: &mut String) {
    if current.is_empty() {
        return;
    }
    parts.push(std::mem::take(current));
}

/// Visible text of an HTML fragment: tags removed, entities decoded.
pub fn text_of(html: &str) -> String {
    let mut out = String::with_capacity(html.len());
    for token in tokenize(html) {
        if let Token::Text(raw) = token {
            out.push_str(&decode_entities(&raw));
        }
    }
    out
}

/// True when the fragment has at least one non-whitespace visible character.
pub fn has_visible_text(html: &str) -> bool {
    text_of(html).chars().any(|ch| !is_invisible_char(ch))
}

fn is_invisible_char(ch: char) -> bool {
    ch.is_whitespace() || matches!(ch, '\u{200b}' | '\u{200c}' | '\u{200d}' | '\u{feff}')
}

/// Returns `true` for CJK ideographs, kana, hangul, and CJK punctuation/forms.
pub(crate) fn is_cjk(ch: char) -> bool {
    matches!(
        ch as u32,
        0x3000..=0x303F
            | 0x3040..=0x30FF
            | 0x3400..=0x4DBF
            | 0x4E00..=0x9FFF
            | 0xAC00..=0xD7AF
            | 0xF900..=0xFAFF
            | 0xFF00..=0xFFEF
            | 0x20000..=0x2FA1F
    )
}

/// Counts `(cjk_chars, non_cjk_chars)` in `text`.
pub(crate) fn script_counts(text: &str) -> (usize, usize) {
    let mut cjk = 0usize;
    let mut non_cjk = 0usize;
    for ch in text.chars() {
        if is_cjk(ch) {
            cjk += 1;
        } else {
            non_cjk += 1;
        }
    }
    (cjk, non_cjk)
}

pub(crate) fn effective_len(text: &str) -> usize {
    let (cjk, non_cjk) = script_counts(text);
    non_cjk + cjk * 3
}

/// Rejects provider output that is empty, absurd in length, obviously
/// untranslated, or that dropped links from the source.
///
/// This is a coarse guard, not a quality metric: it exists to turn a refusal or
/// a prompt echo into a retry instead of poisoning the cache.
pub fn accept_translation(source_html: &str, output_html: &str) -> Result<()> {
    let source = text_of(source_html);
    let output = text_of(output_html);
    let source_len = source.chars().count();
    let output_len = output.chars().count();
    let source_eff = effective_len(&source);
    let output_eff = effective_len(&output);

    if output.trim().is_empty() {
        return Err(Error::TranslationMalformed(
            "the provider returned an empty translation".into(),
        ));
    }
    if super::prompt::contains_segment_marker(&output) {
        return Err(Error::TranslationMalformed(
            "the provider echoed the batch markers instead of translating".into(),
        ));
    }
    if source_eff >= 20 {
        let ratio = output_eff as f64 / source_eff as f64;
        if !(0.2..=3.5).contains(&ratio) {
            return Err(Error::TranslationMalformed(format!(
                "the provider returned an implausible length ({output_len} vs {source_len} chars)"
            )));
        }
    }
    if source_len >= 40 && output.trim() == source.trim() {
        return Err(Error::TranslationMalformed(
            "the provider returned the source text unchanged".into(),
        ));
    }
    for href in hrefs(source_html) {
        if !output_html.contains(&href) {
            return Err(Error::TranslationMalformed(format!(
                "the provider dropped a link (href {href:?})"
            )));
        }
    }
    Ok(())
}

/// Splits one block whose visible text exceeds `max_chars` into text-only
/// chunks at sentence boundaries, for the plain-text fallback path.
pub fn split_long_text(html: &str, max_chars: usize) -> Vec<String> {
    let text = text_of(html);
    if text.chars().count() <= max_chars {
        return vec![html.to_string()];
    }
    let mut chunks = Vec::new();
    let mut current = String::new();
    for sentence in text.split_inclusive(['.', '!', '?', '\n']) {
        if !current.is_empty() && current.chars().count() + sentence.chars().count() > max_chars {
            chunks.push(std::mem::take(&mut current));
        }
        current.push_str(sentence);
    }
    if !current.is_empty() {
        chunks.push(current);
    }
    chunks
}

/// Wraps a plain-text fallback translation in the source block's block tag.
pub fn plain_fallback(source_html: &str, translated_text: &str) -> String {
    let first = top_level_element_name(source_html);
    let tag = match first.as_deref() {
        Some("blockquote") => "blockquote",
        Some("li") => "li",
        _ => "p",
    };
    format!("<{tag}>{}</{tag}>", escape_text(translated_text.trim()))
}

fn top_level_element_name(html: &str) -> Option<String> {
    for token in tokenize(html) {
        if let Token::Start { name, .. } = token
            && is_block(&name)
        {
            return Some(name);
        }
    }
    None
}

fn escape_text(text: &str) -> String {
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

fn hrefs(html: &str) -> Vec<String> {
    let mut out = Vec::new();
    let bytes = html.as_bytes();
    let mut index = 0;
    while let Some(found) = html[index..].find("href=") {
        let start = index + found + "href=".len();
        let mut cursor = start;
        while cursor < bytes.len() && matches!(bytes[cursor], b' ' | b'\t') {
            cursor += 1;
        }
        let Some(&quote) = bytes.get(cursor) else {
            break;
        };
        if quote == b'"' || quote == b'\'' {
            cursor += 1;
            if let Some(end) = html[cursor..].find(quote as char) {
                let value = &html[cursor..cursor + end];
                if !value.is_empty() && !value.starts_with('#') {
                    out.push(value.to_string());
                }
                index = cursor + end + 1;
                continue;
            }
            break;
        }
        // Unquoted attribute value.
        let end = html[cursor..]
            .find([' ', '\t', '>'])
            .map_or(bytes.len(), |offset| cursor + offset);
        let value = html[cursor..end].trim_matches('/');
        if !value.is_empty() && !value.starts_with('#') {
            out.push(value.to_string());
        }
        index = end;
    }
    out
}

fn is_void(name: &str) -> bool {
    VOID_ELEMENTS.contains(&name)
}

fn is_block(name: &str) -> bool {
    BLOCK_ELEMENTS.contains(&name)
}

fn tokenize(html: &str) -> Vec<Token> {
    let bytes = html.as_bytes();
    let mut tokens = Vec::new();
    let mut index = 0;
    let mut text_start = 0;

    while index < bytes.len() {
        if bytes[index] != b'<' {
            index += 1;
            continue;
        }
        let rest = &html[index..];
        if rest.starts_with("<!--") {
            flush_text(&mut tokens, &html[text_start..index]);
            if let Some(end) = rest.find("-->") {
                let end_index = index + end + "-->".len();
                tokens.push(Token::Comment(html[index..end_index].to_string()));
                index = end_index;
            } else {
                tokens.push(Token::Comment(rest.to_string()));
                index = bytes.len();
            }
            text_start = index;
            continue;
        }
        if rest.starts_with("<!") || rest.starts_with("<?") {
            flush_text(&mut tokens, &html[text_start..index]);
            if let Some(end) = rest.find('>') {
                let end_index = index + end + 1;
                tokens.push(Token::Declaration(html[index..end_index].to_string()));
                index = end_index;
            } else {
                tokens.push(Token::Declaration(rest.to_string()));
                index = bytes.len();
            }
            text_start = index;
            continue;
        }
        let (is_end, name_start) = if rest.starts_with("</") {
            (true, index + 2)
        } else {
            (false, index + 1)
        };
        let Some((name, name_end)) = parse_tag_name(html, name_start) else {
            // A literal `<` that is not a tag: keep it as text.
            index += 1;
            continue;
        };
        let Some(close) = find_tag_end(bytes, index) else {
            index += 1;
            continue;
        };
        flush_text(&mut tokens, &html[text_start..index]);
        let raw = html[index..=close].to_string();
        if is_end {
            tokens.push(Token::End { name, raw });
        } else {
            let self_closing = is_self_closing(bytes, name_end, close);
            tokens.push(Token::Start {
                name,
                raw,
                self_closing,
            });
        }
        index = close + 1;
        text_start = index;
    }
    flush_text(&mut tokens, &html[text_start..]);
    tokens
}

fn flush_text(tokens: &mut Vec<Token>, text: &str) {
    if !text.is_empty() {
        tokens.push(Token::Text(text.to_string()));
    }
}

fn parse_tag_name(html: &str, start: usize) -> Option<(String, usize)> {
    let bytes = html.as_bytes();
    // HTML tag names start immediately after `<` or `</` and with a letter.
    // A `<` followed by a space is literal text (`2 < 3`), not a tag.
    if !bytes.get(start).is_some_and(u8::is_ascii_alphabetic) {
        return None;
    }
    let mut index = start;
    while index < bytes.len()
        && (bytes[index].is_ascii_alphanumeric() || matches!(bytes[index], b'-' | b':' | b'_'))
    {
        index += 1;
    }
    Some((html[start..index].to_ascii_lowercase(), index))
}

fn find_tag_end(bytes: &[u8], start: usize) -> Option<usize> {
    let mut index = start + 1;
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

fn is_self_closing(bytes: &[u8], _name_end: usize, close: usize) -> bool {
    let mut index = close;
    while index > 0 {
        index -= 1;
        match bytes[index] {
            b' ' | b'\t' | b'\r' | b'\n' => continue,
            b'/' => return true,
            _ => return false,
        }
    }
    false
}

fn decode_entities(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut index = 0;
    let bytes = text.as_bytes();
    while index < bytes.len() {
        if bytes[index] != b'&' {
            let Some(next) = text[index..].chars().next() else {
                break;
            };
            out.push(next);
            index += next.len_utf8();
            continue;
        }
        let Some(end) = text[index..].find(';') else {
            out.push('&');
            index += 1;
            continue;
        };
        let entity = &text[index + 1..index + end];
        let decoded = match entity {
            "amp" => Some('&'),
            "lt" => Some('<'),
            "gt" => Some('>'),
            "quot" => Some('"'),
            "apos" => Some('\''),
            "nbsp" => Some('\u{00a0}'),
            _ if entity.starts_with("#x") || entity.starts_with("#X") => {
                u32::from_str_radix(&entity[2..], 16)
                    .ok()
                    .and_then(char::from_u32)
            }
            _ if entity.starts_with('#') => {
                entity[1..].parse::<u32>().ok().and_then(char::from_u32)
            }
            _ => None,
        };
        match decoded {
            Some(ch) => {
                out.push(ch);
                index += end + 1;
            }
            None => {
                out.push('&');
                index += 1;
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blocks_partition_the_document_exactly() {
        let html =
            "<p>One</p>\n<p>Two <em>emph</em></p>\n<hr>\n<blockquote><p>Quote</p></blockquote>\n";
        let parts = blocks(html);
        assert_eq!(parts.concat(), html);
        assert_eq!(
            parts,
            vec![
                "<p>One</p>".to_string(),
                "\n<p>Two <em>emph</em></p>".to_string(),
                "\n<hr>".to_string(),
                "\n<blockquote><p>Quote</p></blockquote>\n".to_string(),
            ]
        );
    }

    #[test]
    fn inline_only_content_is_one_block() {
        let html = "Hello <em>world</em><br>again";
        let parts = blocks(html);
        assert_eq!(parts, vec![html.to_string()]);
        assert_eq!(blocks(""), Vec::<String>::new());
    }

    #[test]
    fn attributes_with_angle_brackets_do_not_confuse_the_tokenizer() {
        let html = r#"<p title="a > b">Text</p><p>Next</p>"#;
        let parts = blocks(html);
        assert_eq!(parts.concat(), html);
        assert_eq!(parts.len(), 2);
        assert_eq!(text_of(html), "TextNext");
    }

    #[test]
    fn entities_are_decoded_for_text_but_preserved_in_blocks() {
        let html = "<p>She &amp; he &lt;3 &#39;quoted&#39; &#x263A;</p>";
        assert_eq!(text_of(html), "She & he <3 'quoted' ☺");
        assert_eq!(blocks(html).concat(), html);
        // Unknown entities stay literal rather than disappearing.
        assert_eq!(text_of("<p>&bogus;</p>"), "&bogus;");
    }

    #[test]
    fn comments_and_doctypes_are_kept_out_of_the_text() {
        let html = "<!DOCTYPE html><!-- note --><p>A</p>";
        assert_eq!(text_of(html), "A");
        assert_eq!(blocks(html).concat(), html);
    }

    #[test]
    fn void_and_nested_tags_track_depth() {
        let html = "<div><p>a<br>b</p><p>c</p></div>";
        let parts = blocks(html);
        assert_eq!(parts, vec![html.to_string()]);
        assert_eq!(text_of(html), "abc");
    }

    #[test]
    fn links_are_extracted_for_the_drop_check() {
        let html = r#"<p><a href="https://example.org/x" rel="noopener noreferrer">x</a> and <a href='#fn'>note</a></p>"#;
        assert_eq!(hrefs(html), vec!["https://example.org/x".to_string()]);
    }

    #[test]
    fn accept_translation_rejects_bad_output() {
        let source = "<p>She walked to the harbour and watched the boats return at dusk.</p>";
        assert!(
            accept_translation(
                source,
                "<p>Ela caminhou até o porto e observou os barcos voltarem ao anoitecer.</p>"
            )
            .is_ok()
        );
        assert!(accept_translation(source, "<p></p>").is_err());
        assert!(accept_translation(source, "").is_err());
        assert!(
            accept_translation(source, "<p>ok</p>").is_err(),
            "too short"
        );
        assert!(
            accept_translation(source, &format!("[[[SEG:x:1]]] {source}")).is_err(),
            "batch markers echoed"
        );
        assert!(accept_translation(source, source).is_err(), "untranslated");
        let linked = r#"<p>Read <a href="https://example.org">this</a> now.</p>"#;
        assert!(accept_translation(linked, "<p>Leia isso agora.</p>").is_err());
        assert!(
            accept_translation(
                linked,
                "<p>Leia <a href=\"https://example.org\">isto</a> agora.</p>"
            )
            .is_ok()
        );
        // Very short strings skip the length-ratio guard.
        assert!(accept_translation("<p>I</p>", "<p>Eu</p>").is_ok());
    }

    #[test]
    fn long_text_is_split_and_wrapped_by_the_fallback() {
        let long = format!("<p>{}</p>", "A sentence. ".repeat(40));
        let chunks = split_long_text(&long, 100);
        assert!(chunks.len() > 1);
        assert!(chunks.iter().all(|chunk| chunk.chars().count() <= 120));
        assert!(split_long_text("<p>short</p>", 100)[0].contains("short"));
        let fallback = plain_fallback("<blockquote><em>x</em></blockquote>", "a & b");
        assert_eq!(fallback, "<blockquote>a &amp; b</blockquote>");
        assert_eq!(plain_fallback("plain", "y"), "<p>y</p>");
    }

    #[test]
    fn literal_less_than_is_text() {
        let html = "<p>2 < 3</p>";
        assert_eq!(text_of(html), "2 < 3");
        assert_eq!(blocks(html).concat(), html);
    }

    #[test]
    fn accept_translation_handles_cjk_expansion_and_compression() {
        let zh = "<p>她独自一人穿过静谧的长街，在秋夜微凉的月色下听着远处传来的钟声。</p>";
        let en = "<p>She walked alone down the quiet avenue, listening to the distant bell tolls beneath the crisp autumn moonlight of the night.</p>";
        assert_eq!(zh.chars().count() - 7, 32);
        assert!(en.chars().count() - 7 > 120);
        assert!(accept_translation(zh, en).is_ok());
        assert!(accept_translation(en, zh).is_ok());

        // Truncated, empty, or wildly runaway zh->en output is still rejected.
        assert!(matches!(
            accept_translation(zh, "<p></p>"),
            Err(Error::TranslationMalformed(_))
        ));
        assert!(matches!(
            accept_translation(zh, "<p>ok</p>"),
            Err(Error::TranslationMalformed(_))
        ));
        let runaway = format!("<p>{}</p>", "word ".repeat(200));
        assert!(matches!(
            accept_translation(zh, &runaway),
            Err(Error::TranslationMalformed(_))
        ));
        assert!(matches!(
            accept_translation(zh, &format!("[[SEG:x:1]] {en}")),
            Err(Error::TranslationMalformed(_))
        ));
    }

    #[test]
    fn has_visible_text_ignores_whitespace_and_zero_width_spacers() {
        assert!(!has_visible_text("<p>&nbsp;</p>"));
        assert!(!has_visible_text("<p>　　</p>"));
        assert!(!has_visible_text("<p>&#x200b;</p>"));
        assert!(!has_visible_text("<hr>"));
        assert!(has_visible_text("<p>Hi</p>"));
    }
}
