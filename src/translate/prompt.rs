//! Prompt construction and batch framing for LLM translation engines.
//!
//! A chapter is translated in batches of top-level HTML blocks. The model sees
//! the blocks between unambiguous markers (`[[[SEG:<nonce>:<n>]]]`) and must
//! return the same markers, so a dropped or merged segment is detected instead
//! of being silently cached. The nonce comes from the job, so prose that happens
//! to contain the marker can never be confused with framing.

use super::languages::Language;

/// The two messages sent to a chat-completions provider.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BatchPrompt {
    pub system: String,
    pub user: String,
}

/// Builds the system/user messages for one batch of HTML blocks.
pub fn build(
    source_hint: Option<&str>,
    target: &Language,
    blocks: &[String],
    nonce: &str,
    glossary: &[(String, String)],
    strict: bool,
) -> BatchPrompt {
    let single = blocks.len() == 1;
    let source = match source_hint.map(str::trim).filter(|name| !name.is_empty()) {
        Some(name) => format!("from {name}"),
        None => "from the source language".to_string(),
    };
    let target_name = format!("{} ({})", target.english, target.bcp47);
    let mut system = if single {
        format!(
            "You are a professional literary translator working on fan fiction. \
             Translate the user's text {source} into {target_name}. \
             Preserve meaning, tone, register, characterization, names, honorifics, \
             profanity and formatting. Keep every HTML tag and attribute exactly as \
             it appears and translate only the text between tags. Never translate \
             URLs or work ids. Do not summarize, explain or add \
             commentary: output only the translated HTML."
        )
    } else {
        format!(
            "You are a professional literary translator working on fan fiction. \
             Translate the user's text {source} into {target_name}. \
             Preserve meaning, tone, register, characterization, names, honorifics, \
             profanity and formatting. Keep every HTML tag and attribute exactly as \
             it appears and translate only the text between tags. Never translate \
             URLs, work ids or segment markers. Do not summarize, explain or add \
             commentary: output only the translated segments."
        )
    };
    if strict {
        if single {
            system.push_str(
                " This is a retry: preserve every HTML tag, link and meaning, \
                 and return only the translated block.",
            );
        } else {
            system.push_str(
                " This is a retry: the previous answer lost or merged a segment. \
                 Return every segment exactly once, in order.",
            );
        }
    }
    if !glossary.is_empty() {
        system.push_str(" Preferred term translations: ");
        for (index, (term, translation)) in glossary.iter().take(200).enumerate() {
            if index > 0 {
                system.push_str("; ");
            }
            system.push_str(&format!("{term} → {translation}"));
        }
        system.push('.');
    }

    let mut user = if single {
        String::from("Translate the following HTML block.\n")
    } else {
        String::from(
            "Translate each numbered segment below. Keep the exact segment markers in your \
             answer and return the segments in the same order.\n",
        )
    };
    if let Some(name) = source_hint.map(str::trim).filter(|name| !name.is_empty()) {
        user.push_str(&format!("The declared source language is {name}.\n"));
    }
    user.push('\n');
    if single {
        user.push_str(blocks[0].trim());
    } else {
        for (index, block) in blocks.iter().enumerate() {
            user.push_str(&marker(nonce, index + 1));
            user.push('\n');
            user.push_str(block.trim());
            user.push_str("\n\n");
        }
    }
    BatchPrompt { system, user }
}

/// The exact marker a model must echo for segment `number` (1-based).
pub fn marker(nonce: &str, number: usize) -> String {
    format!("[[[SEG:{nonce}:{number}]]]")
}

/// Parses a model answer into one translated block per expected segment.
///
/// Returns `None` when the answer is missing a marker, repeats one, contains an
/// out-of-range index or has an empty segment. The caller then retries that
/// batch (and eventually falls back to single blocks / plain text).
pub fn parse_response(content: &str, expected: usize, nonce: &str) -> Option<Vec<String>> {
    let prefix = format!("[[[SEG:{nonce}:");
    let mut found: Vec<(usize, String)> = Vec::new();
    let mut cursor = 0usize;

    while let Some(relative) = content[cursor..].find(&prefix) {
        let start = cursor + relative;
        let after_prefix = start + prefix.len();
        let bracket = content[after_prefix..].find("]]]")?;
        let number_text = &content[after_prefix..after_prefix + bracket];
        let number = number_text.trim().parse::<usize>().ok()?;
        let body_start = after_prefix + bracket + 3;
        let body_end = content[body_start..]
            .find(&prefix)
            .map_or(content.len(), |offset| body_start + offset);
        let body = content[body_start..body_end].trim().to_string();
        if body.is_empty() {
            return None;
        }
        found.push((number, body));
        cursor = body_end;
        if body_end >= content.len() {
            break;
        }
    }

    if found.is_empty() && expected == 1 {
        // Single-segment requests (probe, per-block retry) are commonly answered
        // without markers; accept the plain answer unless it carries someone
        // else's framing.
        let trimmed = content.trim();
        if !trimmed.is_empty() && !trimmed.contains("[[[SEG:") {
            return Some(vec![trimmed.to_string()]);
        }
        return None;
    }
    if found.len() != expected {
        return None;
    }
    let mut ordered: Vec<Option<String>> = vec![None; expected];
    for (number, body) in found {
        if !(1..=expected).contains(&number) {
            return None;
        }
        let slot = &mut ordered[number - 1];
        if slot.is_some() {
            return None;
        }
        *slot = Some(body);
    }
    ordered.into_iter().collect()
}

/// Splits `blocks` into one-block batches (used by local engines).
pub fn single_batches(len: usize) -> Vec<Vec<usize>> {
    (0..len).map(|index| vec![index]).collect()
}

/// Splits `blocks` into batches of at most `max_chars` visible characters.
///
/// A single block larger than the budget still gets its own batch; the job
/// rejects blocks above the hard cap, so this cannot loop forever.
pub fn batches(blocks: &[String], max_chars: usize) -> Vec<Vec<usize>> {
    let max_chars = max_chars.max(1);
    let mut batches = Vec::new();
    let mut current: Vec<usize> = Vec::new();
    let mut current_chars = 0usize;
    for (index, block) in blocks.iter().enumerate() {
        let chars = super::html::text_of(block).chars().count();
        if !current.is_empty() && current_chars + chars > max_chars {
            batches.push(std::mem::take(&mut current));
            current_chars = 0;
        }
        current.push(index);
        current_chars += chars;
    }
    if !current.is_empty() {
        batches.push(current);
    }
    batches
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::translate::languages::by_code;

    fn target() -> &'static Language {
        by_code("pt-BR").expect("pt-BR in table")
    }

    #[test]
    fn prompt_names_source_target_and_glossary() {
        let blocks = vec![
            "<p>Hello <em>world</em>.</p>".to_string(),
            "<p>Second.</p>".to_string(),
        ];
        let prompt = build(
            Some("English"),
            target(),
            &blocks,
            "abc",
            &[("Hogwarts".into(), "Hogwarts".into())],
            false,
        );
        assert!(prompt.system.contains("English"));
        assert!(prompt.system.contains("Portuguese (Brazil) (pt-BR)"));
        assert!(prompt.system.contains("Hogwarts"));
        assert!(prompt.user.contains(&marker("abc", 1)));
        assert!(prompt.user.contains(&marker("abc", 2)));
        assert!(prompt.user.contains("<p>Hello <em>world</em>.</p>"));
        let unknown = build(None, target(), &blocks, "abc", &[], true);
        assert!(unknown.system.contains("from the source language"));
        assert!(unknown.system.contains("retry"));
    }

    #[test]
    fn response_parser_round_trips_all_segments() {
        let parsed = parse_response(
            "[[[SEG:n1:1]]]\n<p>Olá <em>mundo</em>.</p>\n\n[[[SEG:n1:2]]]\n<p>Segundo.</p>",
            2,
            "n1",
        )
        .expect("parse");
        assert_eq!(
            parsed,
            vec![
                "<p>Olá <em>mundo</em>.</p>".to_string(),
                "<p>Segundo.</p>".to_string()
            ]
        );
        // A preamble before the first marker is ignored.
        let parsed = parse_response(
            "Here you go:\n[[[SEG:x:1]]] <p>A</p>\n[[[SEG:x:2]]] <p>B</p>",
            2,
            "x",
        )
        .expect("parse with preamble");
        assert_eq!(parsed, vec!["<p>A</p>".to_string(), "<p>B</p>".to_string()]);
    }

    #[test]
    fn response_parser_rejects_missing_duplicate_or_empty_segments() {
        assert!(parse_response("[[[SEG:x:1]]] <p>A</p>", 2, "x").is_none());
        assert!(parse_response("[[[SEG:x:1]]] <p>A</p> [[[SEG:x:1]]] <p>B</p>", 2, "x").is_none());
        assert!(parse_response("[[[SEG:x:1]]] <p>A</p> [[[SEG:x:3]]] <p>B</p>", 2, "x").is_none());
        assert!(parse_response("[[[SEG:x:1]]]   [[[SEG:x:2]]] <p>B</p>", 2, "x").is_none());
        // A one-segment request may come back as plain text.
        assert_eq!(
            parse_response("plain translation", 1, "x"),
            Some(vec!["plain translation".to_string()])
        );
        assert!(parse_response("[[[SEG:other:1]]] x", 1, "x").is_none());
        // A different nonce is not a marker.
        assert!(parse_response("[[[SEG:y:1]]] <p>A</p>", 1, "x").is_none());
    }

    #[test]
    fn batching_respects_the_text_budget() {
        let blocks = vec![
            format!("<p>{}</p>", "a".repeat(60)),
            format!("<p>{}</p>", "b".repeat(60)),
            format!("<p>{}</p>", "c".repeat(60)),
        ];
        assert_eq!(batches(&blocks, 100), vec![vec![0], vec![1], vec![2]]);
        assert_eq!(batches(&blocks, 150), vec![vec![0, 1], vec![2]]);
        assert_eq!(batches(&blocks, 1_000), vec![vec![0, 1, 2]]);
        assert_eq!(batches(&[], 100), Vec::<Vec<usize>>::new());
        // An oversized single block still gets its own batch.
        let big = vec![format!("<p>{}</p>", "x".repeat(500))];
        assert_eq!(batches(&big, 100), vec![vec![0]]);
        assert_eq!(single_batches(0), Vec::<Vec<usize>>::new());
        assert_eq!(single_batches(3), vec![vec![0], vec![1], vec![2]]);
    }

    #[test]
    fn single_block_prompt_omits_segment_markers() {
        let blocks = vec!["<p>你好世界</p>".to_string()];
        let prompt = build(
            Some("Chinese (Simplified)"),
            target(),
            &blocks,
            "nonce1",
            &[("世界".into(), "mundo".into())],
            false,
        );
        assert!(!prompt.system.contains("segment markers"));
        assert!(!prompt.user.contains("[[[SEG:"));
        assert!(prompt.system.contains("Chinese (Simplified)"));
        assert!(prompt.system.contains("Portuguese (Brazil) (pt-BR)"));
        assert!(prompt.system.contains("世界 → mundo"));
        assert!(prompt.user.contains("<p>你好世界</p>"));

        let strict_prompt = build(None, target(), &blocks, "nonce1", &[], true);
        assert!(strict_prompt.system.contains("preserve every HTML tag"));
        assert!(!strict_prompt.user.contains("[[[SEG:"));
    }
}
