-- Image cache for author-embedded `<img>` content.
--
-- AO3 does not host work images: chapter HTML points at third-party hosts, so
-- the reader's browser used to fetch them directly and offline copies lost
-- them. The instance now fetches such images once (bounded, serialized, and
-- disabled by AO3I_IMAGE_CACHE=off), stores the bytes here, and serves them
-- locally to the reader and to the EPUB packager.
--
-- `key` is sha256(normalized URL): one row per image URL; `bytes` is the
-- sniffed image payload (PNG/JPEG/GIF/WebP only). Nothing here is ever an
-- upstream HTML page — the fetcher accepts image magic bytes only.

CREATE TABLE IF NOT EXISTS images (
    key          TEXT PRIMARY KEY,
    url          TEXT NOT NULL,
    content_type TEXT NOT NULL,
    bytes        BLOB NOT NULL,
    byte_len     INTEGER NOT NULL,
    fetched_at   INTEGER NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_images_fetched_at ON images (fetched_at);
