//! In-memory registry for the one running translation job.
//!
//! A job exists only while the process does: its translated blocks are already
//! in SQLite, so a restart loses the progress page but not the work. Only one
//! job runs at a time, the same rule the FlareSolverr solve lock follows.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use crate::time::now_secs;

/// Lifecycle of a translation job.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum JobState {
    Running,
    Done,
    Cancelled,
    Failed(String),
}

impl JobState {
    pub fn is_running(&self) -> bool {
        matches!(self, Self::Running)
    }

    /// `running`, `done`, `cancelled` or `failed` for labels and the run ledger.
    pub fn key(&self) -> &'static str {
        match self {
            Self::Running => "running",
            Self::Done => "done",
            Self::Cancelled => "cancelled",
            Self::Failed(_) => "failed",
        }
    }

    /// Failure text, if any. Already redacted by the caller.
    pub fn error(&self) -> Option<&str> {
        match self {
            Self::Failed(message) => Some(message),
            Self::Running | Self::Done | Self::Cancelled => None,
        }
    }
}

/// Scope of a translation job.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JobScope {
    Chapter,
    Work,
}

impl JobScope {
    pub fn key(self) -> &'static str {
        match self {
            Self::Chapter => "chapter",
            Self::Work => "work",
        }
    }
}

/// One running or recently finished translation job.
#[derive(Debug)]
pub struct TranslationJob {
    pub id: String,
    pub work_id: String,
    pub chapter_idx: i64,
    pub scope: JobScope,
    pub workers: usize,
    pub target_lang: &'static str,
    /// Display label ("Local ... · translategemma:4b"); no key.
    pub engine_label: String,
    /// Cache key (`preset:model`).
    pub engine_key: String,
    pub total: AtomicUsize,
    pub done: AtomicUsize,
    pub chapters_total: AtomicUsize,
    pub chapters_done: AtomicUsize,
    state: Mutex<JobState>,
    cancel: AtomicBool,
    pub started_at: i64,
    started: Instant,
}

impl TranslationJob {
    pub fn new(
        id: String,
        work_id: String,
        chapter_idx: i64,
        target_lang: &'static str,
        engine_label: String,
        engine_key: String,
    ) -> Self {
        Self {
            id,
            work_id,
            chapter_idx,
            scope: JobScope::Chapter,
            workers: 1,
            target_lang,
            engine_label,
            engine_key,
            total: AtomicUsize::new(0),
            done: AtomicUsize::new(0),
            chapters_total: AtomicUsize::new(1),
            chapters_done: AtomicUsize::new(0),
            state: Mutex::new(JobState::Running),
            cancel: AtomicBool::new(false),
            started_at: now_secs(),
            started: Instant::now(),
        }
    }

    pub fn with_scope(mut self, scope: JobScope) -> Self {
        self.scope = scope;
        *self.chapters_total.get_mut() = usize::from(scope == JobScope::Chapter);
        self
    }

    pub fn with_workers(mut self, workers: usize) -> Self {
        self.workers = workers.max(1);
        self
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancel.load(Ordering::SeqCst)
    }

    pub fn request_cancel(&self) {
        self.cancel.store(true, Ordering::SeqCst);
    }

    pub fn state(&self) -> JobState {
        self.state
            .lock()
            .map(|state| state.clone())
            .unwrap_or(JobState::Running)
    }

    pub fn set_state(&self, next: JobState) {
        if let Ok(mut state) = self.state.lock() {
            *state = next;
        }
    }

    /// Elapsed milliseconds, saturating instead of panicking on odd clocks.
    pub fn latency_ms(&self) -> i64 {
        i64::try_from(self.started.elapsed().as_millis()).unwrap_or(i64::MAX)
    }

    /// Immutable copy for the render layer.
    pub fn snapshot(&self) -> JobStatus {
        JobStatus {
            id: self.id.clone(),
            work_id: self.work_id.clone(),
            chapter_idx: self.chapter_idx,
            scope: self.scope,
            workers: self.workers,
            target_lang: self.target_lang.to_string(),
            engine_label: self.engine_label.clone(),
            total: self.total.load(Ordering::SeqCst),
            done: self.done.load(Ordering::SeqCst),
            chapters_total: self.chapters_total.load(Ordering::SeqCst),
            chapters_done: self.chapters_done.load(Ordering::SeqCst),
            state: self.state(),
            started_at: self.started_at,
        }
    }
}

/// Immutable job view for HTML rendering.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JobStatus {
    pub id: String,
    pub work_id: String,
    pub chapter_idx: i64,
    pub scope: JobScope,
    pub workers: usize,
    pub target_lang: String,
    pub engine_label: String,
    pub total: usize,
    pub done: usize,
    pub chapters_total: usize,
    pub chapters_done: usize,
    pub state: JobState,
    pub started_at: i64,
}

impl JobStatus {
    /// 0..=100; 0 while the total is still being computed.
    pub fn percent(&self) -> usize {
        self.done
            .min(self.total)
            .saturating_mul(100)
            .checked_div(self.total)
            .unwrap_or(0)
    }
}

/// Single-slot registry plus a small recent list for the progress redirect.
#[derive(Default)]
pub struct TranslationJobs {
    active: Option<Arc<TranslationJob>>,
    recent: VecDeque<Arc<TranslationJob>>,
}

impl TranslationJobs {
    /// Claims the slot. `Err` carries the job that is already running.
    pub fn start(
        &mut self,
        job: Arc<TranslationJob>,
    ) -> Result<Arc<TranslationJob>, Arc<TranslationJob>> {
        if let Some(active) = &self.active {
            return Err(Arc::clone(active));
        }
        self.active = Some(Arc::clone(&job));
        Ok(job)
    }

    pub fn active(&self) -> Option<Arc<TranslationJob>> {
        self.active.clone()
    }

    /// Recently finished jobs, newest first.
    pub fn recent(&self) -> Vec<Arc<TranslationJob>> {
        self.recent.iter().rev().map(Arc::clone).collect()
    }

    /// Looks a job up by id, running or recently finished.
    pub fn find(&self, id: &str) -> Option<Arc<TranslationJob>> {
        if let Some(active) = &self.active
            && active.id == id
        {
            return Some(Arc::clone(active));
        }
        self.recent.iter().find(|job| job.id == id).map(Arc::clone)
    }

    /// Releases the slot after the runner set a terminal state.
    pub fn finish(&mut self, id: &str) {
        let finished = self.active.as_ref().is_some_and(|job| job.id == id);
        if !finished {
            return;
        }
        if let Some(job) = self.active.take() {
            self.recent.push_back(job);
        }
        while self.recent.len() > crate::consts::TRANSLATION_JOBS_KEPT {
            self.recent.pop_front();
        }
    }

    /// Requests cancellation of a known job. Returns false when unknown.
    pub fn cancel(&self, id: &str) -> bool {
        if let Some(job) = self.find(id) {
            job.request_cancel();
            true
        } else {
            false
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn job(id: &str) -> Arc<TranslationJob> {
        Arc::new(TranslationJob::new(
            id.to_string(),
            "42".into(),
            1,
            "pt-BR",
            "LibreTranslate".into(),
            "libretranslate:default".into(),
        ))
    }

    #[test]
    fn only_one_job_runs_and_finished_jobs_are_findable() {
        let mut jobs = TranslationJobs::default();
        let first = job("a");
        assert!(jobs.start(Arc::clone(&first)).is_ok());
        let second = job("b");
        let busy = jobs.start(second).expect_err("slot is taken");
        assert_eq!(busy.id, "a");
        assert!(jobs.find("a").is_some());
        assert!(jobs.find("b").is_none());

        first.set_state(JobState::Done);
        jobs.finish("a");
        assert!(jobs.active().is_none());
        assert!(
            jobs.find("a").is_some(),
            "finished jobs stay visible briefly"
        );
        assert!(jobs.start(job("c")).is_ok());
        jobs.finish("c");
        assert_eq!(jobs.recent.len(), 2);
    }

    #[test]
    fn snapshot_reports_progress_and_state() {
        let job = job("p");
        job.total.store(4, Ordering::SeqCst);
        job.done.store(1, Ordering::SeqCst);
        let snapshot = job.snapshot();
        assert_eq!(snapshot.percent(), 25);
        assert_eq!(snapshot.state, JobState::Running);
        assert_eq!(snapshot.target_lang, "pt-BR");
        job.set_state(JobState::Failed("HTTP 401".into()));
        assert_eq!(job.snapshot().percent(), 25);
        assert_eq!(job.snapshot().state.error(), Some("HTTP 401"));
        assert!(job.latency_ms() >= 0);
    }

    #[test]
    fn cancellation_is_observable() {
        let mut jobs = TranslationJobs::default();
        let job = job("c");
        assert!(jobs.start(Arc::clone(&job)).is_ok());
        assert!(!job.is_cancelled());
        assert!(jobs.cancel("c"));
        assert!(job.is_cancelled());
        assert!(!jobs.cancel("missing"));
        job.set_state(JobState::Cancelled);
        jobs.finish("c");
        assert_eq!(
            jobs.find("c").map(|job| job.state()),
            Some(JobState::Cancelled)
        );
    }

    #[test]
    fn recent_list_is_bounded() {
        let mut jobs = TranslationJobs::default();
        for index in 0..(crate::consts::TRANSLATION_JOBS_KEPT + 5) {
            let id = format!("j{index}");
            assert!(jobs.start(job(&id)).is_ok());
            jobs.finish(&id);
        }
        assert_eq!(jobs.recent.len(), crate::consts::TRANSLATION_JOBS_KEPT);
        assert!(jobs.find("j0").is_none());
    }
}
