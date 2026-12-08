//! Process-wide constants.
//!
//! One place for timeouts, paths, cookie names and the request identity, so a
//! policy change is a single edit. Inherited habit from MUSIKA's `consts.rs`.

use std::time::Duration;

/// Production upstream. Always overridable through `AO3I_BASE_URL` (sandbox).
pub const BASE_URL: &str = "https://archiveofourown.org";

/// Default request identity. No spoofed browsers (ADR-0002 §5).
///
/// ADR-0002 asks for a project URL and a contact address so an operator can be
/// asked to stop. The owner must supply those; set `AO3I_USER_AGENT` before any
/// public deployment. The default is honest about what it is, which is the
/// minimum this constant can guarantee on its own.
pub const USER_AGENT: &str = concat!(
    "AO3Instance/",
    env!("CARGO_PKG_VERSION"),
    " (offline AO3 reader; contact the instance operator)"
);

/// Session cookie. Signed by Rails; opaque to us (`docs/ao3-internals.md` §4.2).
pub const SESSION_COOKIE: &str = "_otwarchive_session";
/// Load-bearing companion cookie: missing it triggers `/lost_cookie`.
pub const CREDENTIALS_COOKIE: &str = "user_credentials";

/// Where the web app listens by default (loopback only; it holds a session).
pub const DEFAULT_BIND: &str = "127.0.0.1";
pub const DEFAULT_PORT: u16 = 8099;
pub const DB_FILE_NAME: &str = "ao3i.db";

pub const LOGIN_PATH: &str = "/users/login";
pub const LOGOUT_PATH: &str = "/users/logout";
pub const TOKEN_PATH: &str = "/token_dispenser.json";

/// TCP connect budget.
pub const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
/// Whole-request budget for ordinary reads.
pub const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
/// CSRF token fetch is small and on the critical path.
pub const TOKEN_TIMEOUT: Duration = Duration::from_secs(15);
/// Hard cap on a response body. Long multi-chapter works fetched with
/// `?view_full_work=true` can exceed 4 MiB, while 16 MiB still bounds
/// runaway or hostile responses.
pub const MAX_BODY_BYTES: usize = 16 * 1024 * 1024;

/// The client's own floor between upstream requests (the server allows
/// 300/300 s per IP; we stay far below it — ADR-0002).
pub const MIN_REQUEST_SPACING: Duration = Duration::from_secs(2);

/// Rows kept in `http_error_log` before the oldest are pruned.
pub const HTTP_ERROR_LOG_RETENTION: i64 = 500;

/// Host-provided FlareSolverr endpoint (Phase 2.5). Never a build input.
pub const FLARESOLVERR_DEFAULT_URL: &str = "http://127.0.0.1:8191";
/// Liveness probe budget: the service is local, so this is generous.
pub const FLARESOLVERR_PROBE_TIMEOUT: Duration = Duration::from_secs(2);
/// Whole solve budget, including Chromium startup.
pub const FLARESOLVERR_SOLVE_TIMEOUT: Duration = Duration::from_secs(120);
/// Default FlareSolverr `maxTimeout` (challenge-solving budget).
pub const FLARESOLVERR_MAX_TIMEOUT_MS: u64 = 60_000;
/// Minimum gap between two solves, even when the operator clicks again.
pub const FLARESOLVERR_COOLDOWN: Duration = Duration::from_secs(300);
/// Hard cap on successful solves per rolling hour.
pub const FLARESOLVERR_MAX_SOLVES_PER_HOUR: i64 = 6;
/// How long a Cloudflare clearance cookie is considered usable.
pub const FLARESOLVERR_CLEARANCE_TTL: Duration = Duration::from_secs(1_800);
/// Solver events kept in SQLite before pruning.
pub const SOLVER_EVENT_RETENTION: i64 = 200;

/// On-demand translation: whole-request budget per provider call. Local models
/// on CPU are slow, so this is generous; the job is cancellable between calls.
pub const TRANSLATION_REQUEST_TIMEOUT: Duration = Duration::from_secs(180);
/// A translation response is prose, not a page; larger bodies are hostile.
pub const TRANSLATION_MAX_RESPONSE_BYTES: usize = 8 * 1024 * 1024;
/// Refuse to translate a chapter larger than this (cost/runaway guard).
pub const TRANSLATION_MAX_CHAPTER_CHARS: usize = 240_000;
/// One block larger than this is rejected instead of silently truncated.
pub const TRANSLATION_MAX_BLOCK_CHARS: usize = 20_000;
/// Default text budget per provider request, per engine family.
pub const TRANSLATION_CHUNK_DEFAULT_LOCAL: usize = 1_800;
pub const TRANSLATION_CHUNK_DEFAULT_INFERENCE: usize = 4_000;
/// Bounds accepted from the preferences form.
pub const TRANSLATION_CHUNK_MIN: usize = 1_000;
pub const TRANSLATION_CHUNK_MAX: usize = 12_000;
/// Concurrent translation workers (paragraphs within a chapter, or chapters in a whole work).
pub const TRANSLATION_WORKERS_DEFAULT: usize = 1;
pub const TRANSLATION_WORKERS_MIN: usize = 1;
pub const TRANSLATION_WORKERS_MAX: usize = 16;
/// Glossary text cap (one `term => translation` per line).
pub const TRANSLATION_MAX_GLOSSARY_BYTES: usize = 8_000;
/// `translation_runs` rows kept before pruning.
pub const TRANSLATION_RUN_RETENTION: i64 = 200;
/// Finished/running job statuses kept in memory for the progress page.
pub const TRANSLATION_JOBS_KEPT: usize = 20;
/// Maximum tries for a single failed segment (HTML attempts + plain-text fallback).
pub const TRANSLATION_SEGMENT_MAX_TRIES: usize = 4;
/// Hard cap on top-level blocks per LLM batch request.
pub const TRANSLATION_MAX_BATCH_BLOCKS: usize = 20;
/// Small English sample used by "Save & test translation".
pub const TRANSLATION_PROBE_TEXT: &str =
    "The moon rose over the silent city, and the river carried its light to the sea.";
/// Small Chinese sample used by "Save & test translation" when the target is English.
pub const TRANSLATION_PROBE_TEXT_ZH: &str = "月光洒在寂静的城市上，河水载着微光流向大海。";

/// Author-embedded image cache: one request at a time, bounded size and count.
/// The image hosts are third parties, so cap what a single work can pull.
pub const IMAGE_REQUEST_TIMEOUT: Duration = Duration::from_secs(20);
/// Hard cap for one image; larger responses are rejected unread past this.
pub const IMAGE_MAX_BYTES: usize = 8 * 1024 * 1024;
/// Images cached per work, and their total bytes, per caching run.
pub const IMAGE_MAX_PER_WORK: usize = 50;
pub const IMAGE_MAX_TOTAL_BYTES_PER_WORK: usize = 32 * 1024 * 1024;
/// Redirect hops followed while fetching an image (each hop re-validated).
pub const IMAGE_REDIRECT_LIMIT: usize = 3;
/// Longer URLs are not image references we care about.
pub const IMAGE_MAX_URL_CHARS: usize = 2_048;

/// Freshness window for cached live AO3 pages (search, tags, account lists,
/// fandoms, home, public skins): 30 minutes.
pub const PAGE_CACHE_TTL_SECS: i64 = 30 * 60;
/// Maximum cached AO3 pages kept in SQLite before oldest entries are pruned.
pub const PAGE_CACHE_MAX_ROWS: i64 = 500;

/// Built-in display skins (`(value, preferences_label)`). Single source of truth
/// shared by settings loading, `/skin` validation, chapter rendering, and the
/// session preferences UI.
pub const BUILTIN_SKINS: &[(&str, &str)] = &[
    ("auto", "Auto (follow the system light/dark preference)"),
    ("default", "Classic (light)"),
    ("reversi", "Reversi (dark)"),
    ("snow", "Snow (blue on white)"),
    ("frost", "Frost (cool blue)"),
    ("cloud", "Cloud (soft grey)"),
    ("sepia", "Sepia (warm paper)"),
    ("midnight", "Midnight (deep blue)"),
];

/// Returns `true` when `skin` is one of the built-in palettes.
pub fn is_builtin_skin(skin: &str) -> bool {
    BUILTIN_SKINS.iter().any(|(name, _)| *name == skin)
}

/// Returns `true` when `skin` may be stored in `display.skin` (built-in or imported `"public"`).
pub fn is_stored_skin(skin: &str) -> bool {
    skin == "public" || is_builtin_skin(skin)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn skin_validators_accept_known_palettes_and_reject_unknown() {
        for (name, _) in BUILTIN_SKINS {
            assert!(is_builtin_skin(name), "{name}");
            assert!(is_stored_skin(name), "{name}");
        }
        assert!(!is_builtin_skin("public"));
        assert!(is_stored_skin("public"));
        assert!(!is_builtin_skin("neon"));
        assert!(!is_stored_skin("neon"));
    }
}
