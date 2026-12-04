//! On-demand translation of cached chapters.
//!
//! Design (ADR-0009):
//! * The **source language is the one AO3 declares** for the work; the user
//!   chooses only the target in preferences.
//! * Two engine families share one `Engine` facade: an inference API (OpenAI
//!   Chat Completions or Gemini) and a local open-source model (Ollama /
//!   llama.cpp / LibreTranslate).
//! * Chapters are split into top-level HTML blocks, hashed and cached per block,
//!   so a refresh invalidates only what changed and offline rereads are free.
//! * Nothing happens on a `GET`: a job is started by an explicit POST and a
//!   progress page polls it. Partial work survives failures and restarts.

pub mod config;
pub mod engine;
pub mod html;
pub mod jobs;
pub mod languages;
pub mod presets;
pub mod prompt;

use std::collections::{HashMap, VecDeque};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

use tokio::sync::Mutex;

use crate::error::{Error, Result};
use crate::store::{NewTranslationBlock, Store, StoredTranslationBlock};
pub use config::TranslationConfig;
pub use engine::{BatchRequest, Engine, ModelDiscovery, discover_models};
pub use jobs::{JobScope, JobState, JobStatus, TranslationJob, TranslationJobs};
pub use languages::Language;
pub use presets::{EngineFamily, Protocol, TranslationPreset};

use prompt::BatchPrompt;

/// The sanitized source of one chapter, as stored by the reader.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChapterSource {
    /// AO3's declared language name (`works.language`), used as the prompt hint.
    pub declared_language: Option<String>,
    pub title: Option<String>,
    pub body_html: String,
    pub notes_html: Option<String>,
}

/// One unit of translation work.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlanBlock {
    /// `title`, `body` or `notes`.
    pub kind: &'static str,
    /// Sanitized source fragment (plain text for the title).
    pub source_html: String,
    /// SHA-256 of [`Self::source_html`], the cache key.
    pub hash: String,
    /// Cached translation, when one already exists.
    pub translated: Option<String>,
    /// When the cached translation was stored (unix seconds), if any.
    pub created_at: Option<i64>,
    /// Visible character count of the source.
    pub chars: usize,
}

impl PlanBlock {
    pub fn is_cached(&self) -> bool {
        self.translated.is_some()
    }
}

/// A chapter's blocks plus whatever is already cached.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TranslationPlan {
    pub title: Option<PlanBlock>,
    pub body: Vec<PlanBlock>,
    pub notes: Vec<PlanBlock>,
}

impl TranslationPlan {
    /// Blocks that still need a provider call, in body/notes order.
    pub fn missing(&self) -> Vec<&PlanBlock> {
        let mut out: Vec<&PlanBlock> = Vec::new();
        if let Some(title) = &self.title
            && !title.is_cached()
        {
            out.push(title);
        }
        out.extend(self.body.iter().filter(|block| !block.is_cached()));
        out.extend(self.notes.iter().filter(|block| !block.is_cached()));
        out
    }

    /// Visible characters that still need translating.
    pub fn missing_chars(&self) -> usize {
        self.missing().iter().map(|block| block.chars).sum()
    }

    /// Total blocks (cached or not).
    pub fn total_blocks(&self) -> usize {
        usize::from(self.title.is_some()) + self.body.len() + self.notes.len()
    }

    /// Blocks already translated.
    pub fn translated_blocks(&self) -> usize {
        usize::from(self.title.as_ref().is_some_and(PlanBlock::is_cached))
            + self.body.iter().filter(|block| block.is_cached()).count()
            + self.notes.iter().filter(|block| block.is_cached()).count()
    }

    /// True when the whole chapter (title, body and requested notes) is cached.
    pub fn complete(&self) -> bool {
        self.missing().is_empty()
    }
}

/// A fully assembled translated chapter.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChapterTranslation {
    pub title: Option<String>,
    pub body_html: String,
    pub notes_html: Option<String>,
    /// Newest cached block used by this assembly (unix seconds; 0 if unknown).
    pub created_at: i64,
}

/// Builds the block plan for a chapter, reusing cached blocks by hash.
///
/// The caller must have sanitized `body_html`/`notes_html` already (the reader
/// has them sanitized by `render::sanitize`).
pub fn plan(
    source: &ChapterSource,
    translate_notes: bool,
    cached: &[StoredTranslationBlock],
) -> Result<TranslationPlan> {
    let mut cache: HashMap<(String, String), (String, i64)> = HashMap::new();
    for block in cached {
        cache.insert(
            (block.kind.clone(), block.block_hash.clone()),
            (block.html.clone(), block.created_at),
        );
    }

    let title = source
        .title
        .as_deref()
        .map(str::trim)
        .filter(|title| !title.is_empty())
        .map(|title| plan_block("title", title, &cache))
        .transpose()?;

    let body = if source.body_html.is_empty() {
        Vec::new()
    } else {
        html::blocks(&source.body_html)
            .into_iter()
            .map(|block| plan_block("body", &block, &cache))
            .collect::<Result<Vec<_>>>()?
    };

    let notes = if translate_notes {
        source
            .notes_html
            .as_deref()
            .filter(|notes| html::has_visible_text(notes))
            .map(|notes| {
                html::blocks(notes)
                    .into_iter()
                    .map(|block| plan_block("notes", &block, &cache))
                    .collect::<Result<Vec<_>>>()
            })
            .transpose()?
            .unwrap_or_default()
    } else {
        Vec::new()
    };

    let plan = TranslationPlan { title, body, notes };
    let missing_chars = plan.missing_chars();
    if missing_chars > crate::consts::TRANSLATION_MAX_CHAPTER_CHARS {
        return Err(Error::TranslationFailed(format!(
            "this chapter is too large to translate ({missing_chars} characters, limit {})",
            crate::consts::TRANSLATION_MAX_CHAPTER_CHARS
        )));
    }
    if plan.total_blocks() == 0 || !html::has_visible_text(&source.body_html) {
        return Err(Error::TranslationFailed(
            "this chapter has no text to translate".into(),
        ));
    }
    Ok(plan)
}

fn plan_block(
    kind: &'static str,
    source_html: &str,
    cache: &HashMap<(String, String), (String, i64)>,
) -> Result<PlanBlock> {
    let chars = html::text_of(source_html).chars().count();
    if chars > crate::consts::TRANSLATION_MAX_BLOCK_CHARS {
        return Err(Error::TranslationFailed(format!(
            "one paragraph has {chars} characters (limit {}); translate it in a smaller \
             chapter or shorten the paragraph",
            crate::consts::TRANSLATION_MAX_BLOCK_CHARS
        )));
    }
    let hash = crate::store::sha256_hex(source_html.as_bytes());
    let cached_entry = if kind == "title" || html::has_visible_text(source_html) {
        cache.get(&(kind.to_string(), hash.clone())).cloned()
    } else {
        // Whitespace/comment-only fragments are copied through untouched.
        Some((source_html.to_string(), 0))
    };
    let (translated, created_at) = match cached_entry {
        Some((html, at)) => (Some(html), Some(at)),
        None => (None, None),
    };
    Ok(PlanBlock {
        kind,
        source_html: source_html.to_string(),
        hash,
        translated,
        created_at,
        chars,
    })
}

/// Assembles a chapter when every block is cached.
pub fn assemble(plan: &TranslationPlan) -> Option<ChapterTranslation> {
    let title = match &plan.title {
        Some(block) => Some(block.translated.clone()?),
        None => None,
    };
    let body = plan
        .body
        .iter()
        .map(|block| block.translated.clone())
        .collect::<Option<Vec<_>>>()?
        .join("");
    let notes = if plan.notes.is_empty() {
        None
    } else {
        Some(
            plan.notes
                .iter()
                .map(|block| block.translated.clone())
                .collect::<Option<Vec<_>>>()?
                .join(""),
        )
    };
    let created_at = plan
        .title
        .iter()
        .chain(plan.body.iter())
        .chain(plan.notes.iter())
        .filter_map(|block| block.created_at)
        .max()
        .unwrap_or(0);
    Some(ChapterTranslation {
        title,
        body_html: body,
        notes_html: notes,
        created_at,
    })
}

/// Result of a completed job.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JobEnd {
    Done,
    Cancelled,
}

/// One chapter queued inside a whole-work background translation job.
pub struct ChapterWork {
    pub chapter_idx: i64,
    pub source: ChapterSource,
    pub plan: TranslationPlan,
}

/// Partitions a chapter's missing blocks into batches according to provider family and workers.
///
/// * Local providers always send one paragraph (block) per request, so `workers > 1`
///   parallelizes paragraphs across workers.
/// * Inference providers split a chapter across `workers` (capped by `chunk_chars`)
///   when `workers > 1`, or respect `chunk_chars` sequentially when `workers == 1`.
pub(crate) fn chapter_batches(
    html_blocks: &[String],
    config: &TranslationConfig,
    workers: usize,
) -> Vec<Vec<usize>> {
    if config.preset.family == EngineFamily::Local {
        return prompt::single_batches(html_blocks.len());
    }
    if workers <= 1 || html_blocks.len() <= 1 {
        return prompt::batches(html_blocks, config.chunk_chars);
    }
    let total_chars: usize = html_blocks
        .iter()
        .map(|block| html::effective_len(&html::text_of(block)))
        .sum();
    let effective = total_chars.div_ceil(workers).clamp(1, config.chunk_chars);
    prompt::batches(html_blocks, effective)
}

#[derive(Clone)]
struct JobRunner {
    store: Store,
    engine: Arc<Engine>,
    config: Arc<TranslationConfig>,
    job: Arc<TranslationJob>,
    db_lock: Arc<Mutex<()>>,
}

impl JobRunner {
    async fn run_one_batch(
        &self,
        chapter_idx: i64,
        source_hint: Option<&str>,
        missing: &[PlanBlock],
        batch_index: usize,
        indices: &[usize],
    ) -> Result<()> {
        let mut pending: VecDeque<(String, Vec<usize>, bool)> = VecDeque::from([(
            format!("{}-c{chapter_idx}-b{batch_index}", self.job.id),
            indices.to_vec(),
            false,
        )]);
        while let Some((tag, sub_indices, is_split)) = pending.pop_front() {
            if self.job.is_cancelled() {
                return Ok(());
            }
            if sub_indices.len() == 1 {
                let row = self
                    .translate_segment(source_hint, &missing[sub_indices[0]], &tag, None)
                    .await?;
                self.persist_blocks(chapter_idx, missing, &sub_indices, &[row])
                    .await?;
                continue;
            }
            let blocks: Vec<String> = sub_indices
                .iter()
                .map(|index| missing[*index].source_html.clone())
                .collect();
            match self
                .translate_multi_batch(source_hint, &blocks, &tag, is_split)
                .await
            {
                Ok(translated) => {
                    let mut rows: Vec<String> = Vec::with_capacity(sub_indices.len());
                    for (slot, index) in sub_indices.iter().enumerate() {
                        if self.job.is_cancelled() {
                            return Ok(());
                        }
                        let cleaned = self
                            .translate_segment(
                                source_hint,
                                &missing[*index],
                                &format!("{tag}-s{slot}"),
                                translated.get(slot).map(String::as_str),
                            )
                            .await?;
                        rows.push(cleaned);
                    }
                    self.persist_blocks(chapter_idx, missing, &sub_indices, &rows)
                        .await?;
                }
                Err(Error::TranslationMalformed(_)) => {
                    let mid = sub_indices.len() / 2;
                    let left = sub_indices[..mid].to_vec();
                    let right = sub_indices[mid..].to_vec();
                    pending.push_front((format!("{tag}b"), right, true));
                    pending.push_front((format!("{tag}a"), left, true));
                }
                Err(error) => return Err(error),
            }
        }
        Ok(())
    }

    async fn translate_multi_batch(
        &self,
        source_hint: Option<&str>,
        blocks: &[String],
        tag: &str,
        is_split: bool,
    ) -> Result<Vec<String>> {
        let first = self
            .engine
            .translate(&BatchRequest {
                source_hint,
                target: self.config.target,
                blocks,
                glossary: &self.config.glossary,
                nonce: tag,
                strict: is_split,
            })
            .await;
        if is_split {
            return first;
        }
        match first {
            Err(Error::TranslationMalformed(_)) if !self.job.is_cancelled() => {
                let retry_nonce = format!("{tag}-r1");
                self.engine
                    .translate(&BatchRequest {
                        source_hint,
                        target: self.config.target,
                        blocks,
                        glossary: &self.config.glossary,
                        nonce: &retry_nonce,
                        strict: true,
                    })
                    .await
            }
            other => other,
        }
    }

    /// Validates one provider answer, retrying up to
    /// [`crate::consts::TRANSLATION_SEGMENT_MAX_TRIES`] times on malformed output
    /// with a plain-text fallback on the final try.
    async fn translate_segment(
        &self,
        source_hint: Option<&str>,
        block: &PlanBlock,
        tag: &str,
        initial_candidate: Option<&str>,
    ) -> Result<String> {
        let mut last_error: Option<String> = None;
        if let Some(candidate) = initial_candidate {
            match validate_segment(block, candidate) {
                Ok(cleaned) => return Ok(cleaned),
                Err(err) => last_error = Some(error_detail(&err)),
            }
        }

        let max_tries = crate::consts::TRANSLATION_SEGMENT_MAX_TRIES;
        for attempt in 1..=max_tries {
            if self.job.is_cancelled() {
                return Err(Error::TranslationFailed("translation cancelled".into()));
            }
            let is_plain_fallback = attempt == max_tries;
            let (payload, nonce, strict) = if is_plain_fallback {
                (
                    html::text_of(&block.source_html),
                    format!("{tag}-plain-{attempt}"),
                    false,
                )
            } else {
                (
                    block.source_html.clone(),
                    format!("{tag}-t{attempt}"),
                    attempt > 1 || initial_candidate.is_some(),
                )
            };
            let single = vec![payload];
            let response = self
                .engine
                .translate(&BatchRequest {
                    source_hint,
                    target: self.config.target,
                    blocks: &single,
                    glossary: &self.config.glossary,
                    nonce: &nonce,
                    strict,
                })
                .await;
            match response {
                Ok(translated) => {
                    let candidate = translated.first().map(String::as_str).unwrap_or("");
                    let checked = if is_plain_fallback {
                        validate_plain_fallback(block, candidate)
                    } else {
                        validate_segment(block, candidate)
                    };
                    match checked {
                        Ok(cleaned) => return Ok(cleaned),
                        Err(err) => last_error = Some(error_detail(&err)),
                    }
                }
                Err(err @ Error::TranslationMalformed(_)) => {
                    last_error = Some(error_detail(&err));
                }
                Err(other) => return Err(other),
            }
        }

        let detail = last_error.unwrap_or_else(|| "no usable translation returned".into());
        Err(Error::TranslationMalformed(format!(
            "segment failed after {max_tries} tries: {detail}"
        )))
    }

    async fn persist_blocks(
        &self,
        chapter_idx: i64,
        missing: &[PlanBlock],
        indices: &[usize],
        rows: &[String],
    ) -> Result<()> {
        let new_blocks: Vec<NewTranslationBlock<'_>> = indices
            .iter()
            .enumerate()
            .map(|(slot, index)| NewTranslationBlock {
                kind: missing[*index].kind,
                block_hash: &missing[*index].hash,
                html: &rows[slot],
            })
            .collect();
        let _guard = self.db_lock.lock().await;
        self.store
            .put_translation_blocks(
                &self.job.work_id,
                chapter_idx,
                self.config.target.bcp47,
                &self.job.engine_key,
                &new_blocks,
            )
            .await?;
        self.job.done.fetch_add(indices.len(), Ordering::SeqCst);
        Ok(())
    }
}

async fn run_chapter_batches(
    runner: Arc<JobRunner>,
    chapter_idx: i64,
    source_hint: Option<String>,
    missing: Vec<PlanBlock>,
    batches: Vec<Vec<usize>>,
    workers: usize,
    stop: Arc<AtomicBool>,
) -> Result<JobEnd> {
    if batches.is_empty() {
        return Ok(JobEnd::Done);
    }
    let worker_count = workers.clamp(1, batches.len());
    if worker_count == 1 {
        for (batch_index, indices) in batches.iter().enumerate() {
            if runner.job.is_cancelled() || stop.load(Ordering::SeqCst) {
                return Ok(if runner.job.is_cancelled() {
                    JobEnd::Cancelled
                } else {
                    JobEnd::Done
                });
            }
            if let Err(error) = runner
                .run_one_batch(
                    chapter_idx,
                    source_hint.as_deref(),
                    &missing,
                    batch_index,
                    indices,
                )
                .await
            {
                if runner.job.is_cancelled() {
                    return Ok(JobEnd::Cancelled);
                }
                return Err(error);
            }
        }
        return Ok(JobEnd::Done);
    }

    type BatchQueue = Arc<Mutex<VecDeque<(usize, Vec<usize>)>>>;

    let missing = Arc::new(missing);
    let queue: BatchQueue = Arc::new(Mutex::new(batches.into_iter().enumerate().collect()));
    let first_error: Arc<Mutex<Option<Error>>> = Arc::new(Mutex::new(None));
    let mut handles = Vec::with_capacity(worker_count);

    for _ in 0..worker_count {
        let runner = Arc::clone(&runner);
        let missing = Arc::clone(&missing);
        let queue = Arc::clone(&queue);
        let stop = Arc::clone(&stop);
        let first_error = Arc::clone(&first_error);
        let source_hint = source_hint.clone();
        handles.push(tokio::spawn(async move {
            loop {
                if runner.job.is_cancelled() || stop.load(Ordering::SeqCst) {
                    break;
                }
                let next = queue.lock().await.pop_front();
                let Some((batch_index, indices)) = next else {
                    break;
                };
                if let Err(error) = runner
                    .run_one_batch(
                        chapter_idx,
                        source_hint.as_deref(),
                        &missing,
                        batch_index,
                        &indices,
                    )
                    .await
                {
                    if !runner.job.is_cancelled() {
                        stop.store(true, Ordering::SeqCst);
                        let mut slot = first_error.lock().await;
                        if slot.is_none() {
                            *slot = Some(error);
                        }
                    }
                    break;
                }
            }
        }));
    }

    for handle in handles {
        drop(handle.await);
    }
    if runner.job.is_cancelled() {
        return Ok(JobEnd::Cancelled);
    }
    if let Some(error) = first_error.lock().await.take() {
        return Err(error);
    }
    Ok(JobEnd::Done)
}

/// Translates every missing block of a single chapter, storing each batch as it completes.
///
/// With `config.workers > 1`, paragraphs/batches of the chapter run in parallel across workers.
pub async fn run_job(
    store: Store,
    engine: Arc<Engine>,
    config: Arc<TranslationConfig>,
    source: ChapterSource,
    plan: TranslationPlan,
    job: Arc<TranslationJob>,
) -> Result<JobEnd> {
    let missing: Vec<PlanBlock> = plan.missing().into_iter().cloned().collect();
    job.chapters_total.store(1, Ordering::SeqCst);
    job.total.store(missing.len(), Ordering::SeqCst);
    if missing.is_empty() {
        job.chapters_done.store(1, Ordering::SeqCst);
        return Ok(JobEnd::Done);
    }
    let html_blocks: Vec<String> = missing
        .iter()
        .map(|block| block.source_html.clone())
        .collect();
    let batches = chapter_batches(&html_blocks, &config, config.workers);
    let workers = config.workers;
    let runner = Arc::new(JobRunner {
        store,
        engine,
        config,
        job: Arc::clone(&job),
        db_lock: Arc::new(Mutex::new(())),
    });
    let stop = Arc::new(AtomicBool::new(false));
    let end = run_chapter_batches(
        runner,
        job.chapter_idx,
        source.declared_language,
        missing,
        batches,
        workers,
        stop,
    )
    .await?;
    if end == JobEnd::Done {
        job.chapters_done.store(1, Ordering::SeqCst);
    }
    Ok(end)
}

/// Translates multiple chapters in the background: 1 chapter per worker (or
/// paragraph-parallel within the chapter when only 1 chapter needs work).
pub async fn run_work_job(
    store: Store,
    engine: Arc<Engine>,
    config: Arc<TranslationConfig>,
    chapters: Vec<ChapterWork>,
    job: Arc<TranslationJob>,
) -> Result<JobEnd> {
    let total_chapters = chapters.len();
    let total_blocks: usize = chapters
        .iter()
        .map(|chapter| chapter.plan.missing().len())
        .sum();
    job.chapters_total.store(total_chapters, Ordering::SeqCst);
    job.total.store(total_blocks, Ordering::SeqCst);
    if chapters.is_empty() || total_blocks == 0 {
        job.chapters_done.store(total_chapters, Ordering::SeqCst);
        return Ok(JobEnd::Done);
    }

    let db_lock = Arc::new(Mutex::new(()));
    let workers = config.workers;
    let runner = Arc::new(JobRunner {
        store,
        engine,
        config,
        job: Arc::clone(&job),
        db_lock,
    });
    let stop = Arc::new(AtomicBool::new(false));

    if chapters.len() == 1 {
        if let Some(chapter) = chapters.into_iter().next() {
            let missing: Vec<PlanBlock> = chapter.plan.missing().into_iter().cloned().collect();
            let html_blocks: Vec<String> = missing
                .iter()
                .map(|block| block.source_html.clone())
                .collect();
            let batches = chapter_batches(&html_blocks, &runner.config, workers);
            let end = run_chapter_batches(
                Arc::clone(&runner),
                chapter.chapter_idx,
                chapter.source.declared_language,
                missing,
                batches,
                workers,
                stop,
            )
            .await?;
            if end == JobEnd::Done {
                job.chapters_done.store(1, Ordering::SeqCst);
            }
            return Ok(end);
        }
        return Ok(JobEnd::Done);
    }

    let worker_count = workers.clamp(1, chapters.len());
    let queue: Arc<Mutex<VecDeque<ChapterWork>>> = Arc::new(Mutex::new(chapters.into()));
    let first_error: Arc<Mutex<Option<Error>>> = Arc::new(Mutex::new(None));
    let mut handles = Vec::with_capacity(worker_count);

    for _ in 0..worker_count {
        let runner = Arc::clone(&runner);
        let queue = Arc::clone(&queue);
        let stop = Arc::clone(&stop);
        let first_error = Arc::clone(&first_error);
        handles.push(tokio::spawn(async move {
            loop {
                if runner.job.is_cancelled() || stop.load(Ordering::SeqCst) {
                    break;
                }
                let next = queue.lock().await.pop_front();
                let Some(chapter) = next else {
                    break;
                };
                let missing: Vec<PlanBlock> = chapter.plan.missing().into_iter().cloned().collect();
                if missing.is_empty() {
                    runner.job.chapters_done.fetch_add(1, Ordering::SeqCst);
                    continue;
                }
                let html_blocks: Vec<String> = missing
                    .iter()
                    .map(|block| block.source_html.clone())
                    .collect();
                let batches = chapter_batches(&html_blocks, &runner.config, 1);
                match run_chapter_batches(
                    Arc::clone(&runner),
                    chapter.chapter_idx,
                    chapter.source.declared_language,
                    missing,
                    batches,
                    1,
                    Arc::clone(&stop),
                )
                .await
                {
                    Ok(JobEnd::Done) => {
                        if !stop.load(Ordering::SeqCst) {
                            runner.job.chapters_done.fetch_add(1, Ordering::SeqCst);
                        }
                    }
                    Ok(JobEnd::Cancelled) => break,
                    Err(error) => {
                        if !runner.job.is_cancelled() {
                            stop.store(true, Ordering::SeqCst);
                            let mut slot = first_error.lock().await;
                            if slot.is_none() {
                                *slot = Some(error);
                            }
                        }
                        break;
                    }
                }
            }
        }));
    }

    for handle in handles {
        drop(handle.await);
    }
    if job.is_cancelled() {
        return Ok(JobEnd::Cancelled);
    }
    if let Some(error) = first_error.lock().await.take() {
        return Err(error);
    }
    Ok(JobEnd::Done)
}

fn validate_segment(block: &PlanBlock, candidate: &str) -> Result<String> {
    if block.kind == "title" {
        return title_text(candidate).ok_or_else(|| {
            Error::TranslationMalformed("provider returned an unusable title translation".into())
        });
    }
    html::accept_translation(&block.source_html, candidate)?;
    Ok(crate::render::sanitize(candidate))
}

fn validate_plain_fallback(block: &PlanBlock, candidate: &str) -> Result<String> {
    if prompt::contains_segment_marker(candidate) {
        return Err(Error::TranslationMalformed(
            "the provider echoed the batch markers instead of translating".into(),
        ));
    }
    let text = html::text_of(candidate);
    if text.trim().is_empty() {
        return Err(Error::TranslationMalformed(
            "provider returned no usable translation for a paragraph".into(),
        ));
    }
    if block.kind == "title" {
        return Ok(text.trim().to_string());
    }
    Ok(html::plain_fallback(&block.source_html, &text))
}

fn error_detail(error: &Error) -> String {
    let text = error.to_string();
    text.strip_prefix("translation failed: ")
        .unwrap_or(&text)
        .to_string()
}

fn title_text(candidate: &str) -> Option<String> {
    if prompt::contains_segment_marker(candidate) {
        return None;
    }
    let text = html::text_of(candidate);
    let text = text.trim();
    if text.is_empty() {
        None
    } else {
        Some(text.to_string())
    }
}

/// Builds the engine, translates a fixed sample and reports latency.
pub async fn probe(config: &TranslationConfig, allow_remote: bool) -> Result<(String, u64)> {
    let engine = Engine::build(config, allow_remote)?;
    let started = Instant::now();
    let text = engine.probe(config.target).await?;
    let elapsed = started.elapsed().as_millis().try_into().unwrap_or(u64::MAX);
    Ok((html::text_of(&text).trim().to_string(), elapsed))
}

/// Cached-blocks lookup used by the reader and the job starter.
pub async fn cached_blocks(
    store: &Store,
    work_id: &str,
    chapter_idx: i64,
    target_lang: &str,
    engine_key: &str,
) -> Result<Vec<StoredTranslationBlock>> {
    store
        .get_translation_blocks(work_id, chapter_idx, target_lang, engine_key)
        .await
}

/// Records a finished (or failed) run without leaking the provider key.
pub async fn record_run(
    store: &Store,
    job: &TranslationJob,
    config: &TranslationConfig,
    blocks: usize,
    chars: usize,
    outcome: &str,
    error: Option<&str>,
) -> Result<()> {
    store
        .record_translation_run(&crate::store::NewTranslationRun {
            work_id: &job.work_id,
            chapter_idx: job.chapter_idx,
            target_lang: config.target.bcp47,
            engine: &job.engine_key,
            blocks: i64::try_from(blocks).unwrap_or(i64::MAX),
            chars: i64::try_from(chars).unwrap_or(i64::MAX),
            latency_ms: job.latency_ms(),
            outcome,
            error,
        })
        .await
}

/// Exposed for tests: the exact prompt a batch would send.
pub fn prompt_for(
    source_hint: Option<&str>,
    target: &Language,
    blocks: &[String],
    nonce: &str,
    glossary: &[(String, String)],
    strict: bool,
) -> BatchPrompt {
    prompt::build(source_hint, target, blocks, nonce, glossary, strict)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::sha256_hex;

    fn source() -> ChapterSource {
        ChapterSource {
            declared_language: Some("English".into()),
            title: Some("The Harbour".into()),
            body_html: "<p>First paragraph.</p>\n<p>Second <em>paragraph</em>.</p>".into(),
            notes_html: Some("<p>A note.</p>".into()),
        }
    }

    fn cached_for(source: &ChapterSource) -> Vec<StoredTranslationBlock> {
        Vec::from([
            StoredTranslationBlock {
                kind: "title".into(),
                block_hash: sha256_hex(source.title.as_deref().unwrap_or("").as_bytes()),
                html: "O Porto".into(),
                created_at: 1_700_000_000,
            },
            StoredTranslationBlock {
                kind: "body".into(),
                block_hash: sha256_hex(b"<p>First paragraph.</p>"),
                html: "<p>Primeiro paragrafo.</p>".into(),
                created_at: 1_700_000_000,
            },
            StoredTranslationBlock {
                kind: "notes".into(),
                block_hash: sha256_hex(b"<p>A note.</p>"),
                html: "<p>Uma nota.</p>".into(),
                created_at: 1_700_000_000,
            },
        ])
    }

    #[test]
    fn plan_reuses_cached_blocks_by_hash() {
        let source = source();
        let cached = cached_for(&source);
        let plan = plan(&source, true, &cached).unwrap();
        assert_eq!(plan.total_blocks(), 4);
        assert_eq!(plan.translated_blocks(), 3);
        assert_eq!(plan.missing().len(), 1);
        assert_eq!(plan.missing()[0].kind, "body");
        assert!(!plan.complete());
        assert!(assemble(&plan).is_none());
    }

    #[test]
    fn plan_completes_and_assembles_in_order() {
        let source = source();
        let mut cached = cached_for(&source);
        cached.push(StoredTranslationBlock {
            kind: "body".into(),
            block_hash: sha256_hex(b"\n<p>Second <em>paragraph</em>.</p>"),
            html: "\n<p>Segundo <em>paragrafo</em>.</p>".into(),
            created_at: 1_700_000_100,
        });
        let plan = plan(&source, true, &cached).unwrap();
        assert!(plan.complete());
        let assembled = assemble(&plan).expect("assembled");
        assert_eq!(assembled.title.as_deref(), Some("O Porto"));
        assert_eq!(
            assembled.body_html,
            "<p>Primeiro paragrafo.</p>\n<p>Segundo <em>paragrafo</em>.</p>"
        );
        assert_eq!(assembled.notes_html.as_deref(), Some("<p>Uma nota.</p>"));
    }

    #[test]
    fn plan_can_skip_notes_and_copies_blank_blocks() {
        let source = ChapterSource {
            declared_language: None,
            title: None,
            body_html: "<p>A</p>   <p>B</p>".into(),
            notes_html: Some("<p>note</p>".into()),
        };
        let plan = plan(&source, false, &[]).unwrap();
        assert!(plan.notes.is_empty());
        assert_eq!(plan.body.len(), 2);
        assert_eq!(plan.missing().len(), 2);
        assert_eq!(plan.missing_chars(), 5);
    }

    #[test]
    fn plan_rejects_empty_chapters_and_oversized_blocks() {
        let empty = ChapterSource {
            declared_language: None,
            title: None,
            body_html: "<p>   </p>".into(),
            notes_html: None,
        };
        assert!(plan(&empty, true, &[]).is_err());
        let huge = ChapterSource {
            declared_language: None,
            title: None,
            body_html: format!(
                "<p>{}</p>",
                "x".repeat(crate::consts::TRANSLATION_MAX_BLOCK_CHARS + 1)
            ),
            notes_html: None,
        };
        let error = plan(&huge, true, &[]).unwrap_err();
        assert!(error.to_string().contains("limit"), "{error}");
    }

    #[test]
    fn provider_output_sanitization_happens_before_caching() {
        let source = "<p>Safe.</p>";
        assert!(html::accept_translation(source, "<p>Seguro.</p><script>x()</script>").is_ok());
        let cleaned = crate::render::sanitize("<p>Seguro.</p><script>x()</script>");
        assert!(!cleaned.contains("script"), "{cleaned}");
    }

    #[test]
    fn chapter_batches_scale_with_workers_and_provider_family() {
        let blocks = vec![
            format!("<p>{}</p>", "a".repeat(200)),
            format!("<p>{}</p>", "b".repeat(200)),
            format!("<p>{}</p>", "c".repeat(200)),
            format!("<p>{}</p>", "d".repeat(200)),
        ];
        let mut inference = TranslationConfig::defaults();
        inference.preset = presets::by_id("nano-gpt");
        inference.chunk_chars = 1_000;
        assert_eq!(
            chapter_batches(&blocks, &inference, 1),
            vec![vec![0, 1, 2, 3]]
        );
        assert_eq!(
            chapter_batches(&blocks, &inference, 4),
            vec![vec![0], vec![1], vec![2], vec![3]]
        );

        let local = TranslationConfig::defaults();
        assert_eq!(
            chapter_batches(&blocks, &local, 1),
            vec![vec![0], vec![1], vec![2], vec![3]]
        );
        assert_eq!(
            chapter_batches(&blocks, &local, 4),
            vec![vec![0], vec![1], vec![2], vec![3]]
        );
    }

    #[test]
    fn plan_copies_nbsp_and_ideographic_spacers_without_calling_provider() {
        let source = ChapterSource {
            declared_language: Some("Chinese".into()),
            title: None,
            body_html: "<p>第一段。</p><p>&nbsp;</p><p>　　</p><hr><p>第二段。</p>".into(),
            notes_html: None,
        };
        let plan = plan(&source, false, &[]).unwrap();
        assert_eq!(plan.total_blocks(), 5);
        assert_eq!(plan.translated_blocks(), 3);
        let missing = plan.missing();
        assert_eq!(missing.len(), 2);
        assert_eq!(missing[0].source_html, "<p>第一段。</p>");
        assert_eq!(missing[1].source_html, "<p>第二段。</p>");
    }
}
