-- On-demand machine translation of cached chapters (inference API or a local
-- open-source translation service). Blocks are keyed by the hash of their
-- sanitized source HTML, so a refreshed chapter invalidates only what changed
-- and repeated paragraphs share one translation.
CREATE TABLE IF NOT EXISTS translation_blocks (
    work_id     TEXT NOT NULL,
    chapter_idx INTEGER NOT NULL,
    target_lang TEXT NOT NULL,              -- canonical BCP-47 (e.g. pt-BR)
    engine      TEXT NOT NULL,              -- "{preset}:{model}" cache key
    kind        TEXT NOT NULL,              -- 'title' | 'body' | 'notes'
    block_hash  TEXT NOT NULL,              -- sha256 of the sanitized source block
    html        TEXT NOT NULL,              -- translated text (already sanitized)
    created_at  INTEGER NOT NULL,
    PRIMARY KEY (work_id, chapter_idx, target_lang, engine, kind, block_hash)
);

CREATE INDEX IF NOT EXISTS idx_translation_blocks_lookup
    ON translation_blocks (work_id, target_lang, engine);

-- One row per translation job attempt: cost/latency visibility on Diagnostics.
CREATE TABLE IF NOT EXISTS translation_runs (
    id          INTEGER PRIMARY KEY AUTOINCREMENT,
    at          INTEGER NOT NULL,
    work_id     TEXT NOT NULL,
    chapter_idx INTEGER NOT NULL,
    target_lang TEXT NOT NULL,
    engine      TEXT NOT NULL,
    blocks      INTEGER NOT NULL,
    chars       INTEGER NOT NULL,
    latency_ms  INTEGER NOT NULL,
    outcome     TEXT NOT NULL,              -- 'done' | 'failed' | 'cancelled'
    error       TEXT
);

CREATE INDEX IF NOT EXISTS idx_translation_runs_at ON translation_runs (at DESC);
