//! Prompt construction and batch framing for LLM translation engines.
//!
//! A chapter is translated in batches of top-level HTML blocks. The model sees
//! the blocks between unambiguous markers (`[[[SEG:<nonce>:<n>]]]`) and must
//! return the same markers, so a dropped or merged segment is detected instead
//! of being silently cached. The nonce comes from the job, so prose that happens
//! to contain the marker can never be confused with framing.

use std::fmt;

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

/// True when `text` contains raw segment-marker framing.
pub(crate) fn contains_segment_marker(text: &str) -> bool {
    text.contains("[[[SEG:") || text.contains("[[SEG:")
}

/// Detailed reason why a batch response could not be aligned with input blocks.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BatchParseError {
    NoSegments { expected: usize },
    WrongCount { got: usize, expected: usize },
    OutOfRange { number: usize, expected: usize },
    Duplicate { number: usize },
    EmptySegment { number: usize },
    EmptySingle,
    UnexpectedMarker,
}

impl fmt::Display for BatchParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NoSegments { expected } => {
                write!(f, "no segment markers found (expected {expected})")
            }
            Self::WrongCount { got, expected } => {
                write!(f, "got {got} of {expected} segments")
            }
            Self::OutOfRange { number, expected } => {
                write!(
                    f,
                    "out-of-range segment #{number} (expected 1..={expected})"
                )
            }
            Self::Duplicate { number } => write!(f, "repeated segment #{number}"),
            Self::EmptySegment { number } => write!(f, "empty segment #{number}"),
            Self::EmptySingle => write!(f, "empty response"),
            Self::UnexpectedMarker => {
                write!(f, "unexpected segment marker in single-block response")
            }
        }
    }
}

/// Parses a model answer into one translated block per expected segment,
/// returning a specific [`BatchParseError`] on mismatch.
pub fn parse_response_detailed(
    content: &str,
    expected: usize,
    nonce: &str,
) -> std::result::Result<Vec<String>, BatchParseError> {
    let mut markers: Vec<(usize, usize, usize)> = Vec::new();
    let mut cursor = 0usize;
    while let Some((start, end, number)) = find_next_marker(content, cursor, nonce) {
        markers.push((start, end, number));
        cursor = end;
    }

    if markers.is_empty() {
        if expected == 1 {
            // Single-segment requests (probe, per-block retry) are commonly answered
            // without markers; accept the plain answer unless it carries someone
            // else's framing.
            let trimmed = content.trim();
            if trimmed.is_empty() {
                return Err(BatchParseError::EmptySingle);
            }
            if contains_segment_marker(trimmed) {
                return Err(BatchParseError::UnexpectedMarker);
            }
            return Ok(vec![trimmed.to_string()]);
        }
        return Err(BatchParseError::NoSegments { expected });
    }

    let mut found: Vec<(usize, String)> = Vec::with_capacity(markers.len());
    for idx in 0..markers.len() {
        let (_, body_start, number) = markers[idx];
        let body_end = markers
            .get(idx + 1)
            .map_or(content.len(), |&(next_start, _, _)| next_start);
        let body = content[body_start..body_end].trim().to_string();
        if body.is_empty() {
            return Err(BatchParseError::EmptySegment { number });
        }
        found.push((number, body));
    }

    let mut ordered: Vec<Option<String>> = vec![None; expected];
    for (number, body) in &found {
        if !(1..=expected).contains(number) {
            return Err(BatchParseError::OutOfRange {
                number: *number,
                expected,
            });
        }
        let slot = &mut ordered[*number - 1];
        if slot.is_some() {
            return Err(BatchParseError::Duplicate { number: *number });
        }
        *slot = Some(body.clone());
    }

    if found.len() != expected {
        return Err(BatchParseError::WrongCount {
            got: found.len(),
            expected,
        });
    }

    ordered
        .into_iter()
        .collect::<Option<Vec<String>>>()
        .ok_or(BatchParseError::WrongCount {
            got: found.len(),
            expected,
        })
}

/// Parses a model answer into one translated block per expected segment.
///
/// Returns `None` when the answer is missing a marker, repeats one, contains an
/// out-of-range index or has an empty segment. The caller then retries that
/// batch (and eventually falls back to single blocks / plain text).
pub fn parse_response(content: &str, expected: usize, nonce: &str) -> Option<Vec<String>> {
    parse_response_detailed(content, expected, nonce).ok()
}

fn find_next_marker(content: &str, mut from: usize, nonce: &str) -> Option<(usize, usize, usize)> {
    while let Some(rel) = content[from..].find("[[") {
        let marker_start = from + rel;
        if let Some((marker_end, number)) = parse_marker_at(content, marker_start, nonce) {
            return Some((marker_start, marker_end, number));
        }
        from = marker_start + 2;
    }
    None
}

fn parse_marker_at(content: &str, start: usize, nonce: &str) -> Option<(usize, usize)> {
    let rest = content[start..].strip_prefix("[[")?;
    let rest = rest.strip_prefix('[').unwrap_or(rest);
    let rest = skip_hspace(rest).strip_prefix("SEG")?;
    let rest = skip_hspace(rest).strip_prefix(':')?;
    let rest = skip_hspace(rest).strip_prefix(nonce)?;
    let rest = skip_hspace(rest).strip_prefix(':')?;
    let rest = skip_hspace(rest);
    let digits_len = rest.bytes().take_while(u8::is_ascii_digit).count();
    if digits_len == 0 {
        return None;
    }
    let number = rest[..digits_len].parse::<usize>().ok()?;
    let rest = skip_hspace(&rest[digits_len..]).strip_prefix("]]")?;
    let rest = rest.strip_prefix(']').unwrap_or(rest);
    let marker_end = content.len() - rest.len();
    Some((marker_end, number))
}

fn skip_hspace(text: &str) -> &str {
    text.trim_start_matches([' ', '\t'])
}

/// Splits `blocks` into one-block batches (used by local engines).
pub fn single_batches(len: usize) -> Vec<Vec<usize>> {
    (0..len).map(|index| vec![index]).collect()
}

/// Splits `blocks` into batches of at most `max_chars` effective characters
/// and at most [`crate::consts::TRANSLATION_MAX_BATCH_BLOCKS`] blocks.
///
/// A single block larger than the budget still gets its own batch; the job
/// rejects blocks above the hard cap, so this cannot loop forever.
pub fn batches(blocks: &[String], max_chars: usize) -> Vec<Vec<usize>> {
    let max_chars = max_chars.max(1);
    let mut batches = Vec::new();
    let mut current: Vec<usize> = Vec::new();
    let mut current_chars = 0usize;
    for (index, block) in blocks.iter().enumerate() {
        let chars = super::html::effective_len(&super::html::text_of(block));
        if !current.is_empty()
            && (current_chars + chars > max_chars
                || current.len() >= crate::consts::TRANSLATION_MAX_BATCH_BLOCKS)
        {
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
    fn detailed_parser_reports_specific_errors_and_tolerates_minor_marker_drift() {
        assert_eq!(
            parse_response_detailed("plain prose without markers", 2, "x"),
            Err(BatchParseError::NoSegments { expected: 2 })
        );
        assert_eq!(
            parse_response_detailed("[[[SEG:x:1]]] <p>A</p>", 2, "x"),
            Err(BatchParseError::WrongCount {
                got: 1,
                expected: 2
            })
        );
        assert_eq!(
            parse_response_detailed("[[[SEG:x:1]]] <p>A</p> [[[SEG:x:1]]] <p>B</p>", 2, "x"),
            Err(BatchParseError::Duplicate { number: 1 })
        );
        assert_eq!(
            parse_response_detailed("[[[SEG:x:1]]] <p>A</p> [[[SEG:x:3]]] <p>B</p>", 2, "x"),
            Err(BatchParseError::OutOfRange {
                number: 3,
                expected: 2
            })
        );
        assert_eq!(
            parse_response_detailed("[[[SEG:x:1]]]   [[[SEG:x:2]]] <p>B</p>", 2, "x"),
            Err(BatchParseError::EmptySegment { number: 1 })
        );
        assert_eq!(
            parse_response_detailed("   ", 1, "x"),
            Err(BatchParseError::EmptySingle)
        );
        assert_eq!(
            parse_response_detailed("[[SEG:other:1]] x", 1, "x"),
            Err(BatchParseError::UnexpectedMarker)
        );

        // Tolerates two-bracket markers and internal whitespace when the nonce matches.
        let parsed = parse_response_detailed(
            "[[SEG:n1:1]] <p>Um</p>\n[[[ SEG : n1 : 2 ]]] <p>Dois</p>",
            2,
            "n1",
        )
        .expect("tolerant parse");
        assert_eq!(
            parsed,
            vec!["<p>Um</p>".to_string(), "<p>Dois</p>".to_string()]
        );
        // Still rejects a mismatched nonce.
        assert_eq!(
            parse_response_detailed("[[SEG:other:1]] <p>A</p>", 1, "n1"),
            Err(BatchParseError::UnexpectedMarker)
        );
    }

    #[test]
    fn batching_weights_cjk_and_caps_block_count() {
        let cjk = vec![format!("<p>{}</p>", "字".repeat(200)); 3];
        // Each block is 200 CJK chars = 600 effective chars, so 1000 fits 1 per batch.
        assert_eq!(batches(&cjk, 1_000), vec![vec![0], vec![1], vec![2]]);

        let many = vec!["<p>hi</p>".to_string(); 45];
        let grouped = batches(&many, 10_000);
        assert_eq!(grouped.len(), 3);
        assert_eq!(
            grouped[0].len(),
            crate::consts::TRANSLATION_MAX_BATCH_BLOCKS
        );
        assert_eq!(
            grouped[1].len(),
            crate::consts::TRANSLATION_MAX_BATCH_BLOCKS
        );
        assert_eq!(grouped[2].len(), 5);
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
