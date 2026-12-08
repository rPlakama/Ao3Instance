# ADR-0010 — Export cached works as an EPUB library

- **Status:** Accepted (2026-12-07)
- **Date:** 2026-12-07
- **Related:** ADR-0002 (access posture), ADR-0004 (where the EPUB comes from),
  ADR-0009 (preferences pattern)

## Context

The owner asked that the instance "be able to create epubs from works that it
caches, separating by chapters", configured by a preference that reads **Save
cached works as epubs in `<path>`**, laid out as
`libraryroot → work name → work-chapter-n.epub`, with metadata carrying the
author and the rest of the work header, and a cover made of random colours.

The cache already stores everything needed: `works` (title, authors, summary,
tags, rating, language, dates) and `chapters` (index, title, sanitized-at-render
HTML, notes). ADR-0004 established that the app builds EPUBs locally instead of
requesting AO3's `/downloads/` export, which robots.txt disallows; this feature
is the consumer of that decision.

Constraints carried over from ADR-0002:

- no background crawling or batch fetching — an export must not fetch page HTML
  from AO3;
- the EPUB must be readable offline and self-contained;
- author content is untrusted and must pass the same sanitizer as the reader.

AO3 images are remote third-party references. EPUB 3 permits remote resources
only for audio/video, not images, so embedding them requires local bytes. Those
bytes come from the image cache described in
[ADR-0011](0011-image-cache.md); the follow-up that fills that cache is bounded
and triggered by the user caching the work, never by the export itself.

## Decision

1. **Opt-in preference, stored locally.** `/session/library` ("Library" tab)
   exposes the switch and the folder. The keys are `library.epub_enabled` and
   `library.epub_root` in the existing `settings` table; the default root is
   `<data_dir>/library`, the default state is off. The path must be absolute;
   the server creates it on save and reports creation errors in the UI.
2. **One EPUB per chapter, in the requested tree.** Files are written as
   `<path>/<work name>/<work name>-chapter-<n>.epub`. `<work name>` is the AO3
   title reduced to one filesystem-safe path component (path separators and
   other reserved characters become `-`, empty/`.`/`..` fall back to
   `work-<ao3 id>`). A hidden `.ao3-work-id` marker inside each folder records
   the owner; a second work whose title collides with an existing folder is
   written to `<work name> [<ao3 id>]` instead, so one export can never prune
   another work's books.
3. **EPUB 3 package, generated in-house.** A small `src/epub` module writes the
   container directly: stored-ZIP entries (mimetype first, uncompressed, no extra
   field), `container.xml`, OPF 3 package, navigation document, XHTML documents,
   CSS, a title page, the chapter, cached author images used by that chapter, and
   a generated cover. No crate is added: the ZIP writer, CRC-32, Adler-32 and
   the palette PNG encoder are a few dozen lines each, and the alternative would
   be a dependency for output this small.
4. **Metadata follows the work header.** The OPF carries `dc:identifier`
   (`urn:ao3:work:<id>:chapter:<n>`), `dc:title` (work title plus chapter
   heading), one `dc:creator` per author with `aut` role/display-seq, the
   AO3-declared language mapped to BCP-47 (`und` when unknown), publisher,
   `dc:date` (when AO3 has one), AO3 source URL, summary as `dc:description`, the
   rating and every tag group as `dc:subject`, and the required
   `dcterms:modified`. The title page repeats the human-readable version.
5. **Covers are random colours.** Every chapter book gets a generated
   120×180 indexed PNG: a random hue palette arranged as a spine, diagonal
   ribbon, emblem and title bars. It is deterministic for a seed but the seed is
   clock-plus-work-and-chapter, so a refresh produces a new banner. No fonts,
   no image library, no text.
6. **Author HTML is sanitized; cached images are embedded.** The chapter and
   notes go through the reader's ammonia allowlist. `<img src>` values present
   in the image cache (ADR-0011) are rewritten to package-relative
   `images/<sha256>.<ext>` paths, added to the ZIP and listed in the OPF
   manifest. `<picture>`/`<source>` elements are removed, and `<img>` elements
   whose bytes are not cached are dropped rather than left as remote
   references. The fragment is then converted from HTML5 serialization to XHTML
   (void elements closed, `&nbsp;` replaced) and XML-invalid control characters
   are stripped. External hyperlinks remain as links.
7. **Best-effort, never load-bearing.** Export runs after a work is cached or
   refreshed while the switch is on, through `spawn_blocking`, and after an
   explicit **Export cached works now**. Files are written atomically
   (temp + rename). Failure is logged on stderr and never fails the read or the
   write that triggered it. A re-export replaces the chapter files and removes
   stale `<work name>-chapter-*.epub` files whose chapter is gone.

## Consequences

- The reader's offline library doubles as a portable e-reader shelf. The export
  itself makes no network request; images it embeds were already cached by the
  bounded follow-up in ADR-0011.
- Fidelity differs from AO3's official EPUB: cached images are present but
  uncached ones are omitted, work skins are not applied, and each chapter is a
  separate book instead of one book with a spine. Formatting, notes, summary,
  tags and bylines are preserved.
- The library folder is user-chosen, so a bad path is a configuration error, not
  a crash; the settings page validates and reports it. The one marker file per
  work folder is an implementation detail of collision safety, not part of the
  documented tree.
- The packager is testable offline from `StoredWork`/`StoredChapter` fixtures;
  no test talks to AO3 for this feature.

## Test

- Unit: work-name sanitization (separators, empty, reserved, length), chapter
  file naming, preference round-trip, ZIP entry order/CRC, PNG structure and
  determinism, OPF metadata (creators, tags, language, dates, cover property),
  XHTML conversion (closed void tags, no `&nbsp;`), image embedding (manifest
  item, local `src`, uncached/remote images dropped), export tree and stale-file
  removal.
- Integration: `tests/epub_library.rs` enables the preference through the form
  and checks one EPUB per chapter at the chosen root, chapter separation,
  metadata (every author and tag), the PNG cover, export-now backfill, off by
  default and path rejection; `tests/images_cache.rs` checks that a cached image
  is embedded in the chapter EPUB, listed in the manifest, served locally to the
  reader, and that uncached/non-image URLs are dropped.
- Manual (recorded 2026-12-07): `unzip -t` clean, Python `xml.etree` parses
  every XML document, a PNG chunk/CRC/scanline check passes, and epubcheck
  **5.3.0** reports "No errors or warnings detected" (0 fatals / 0 errors /
  0 warnings) for both chapter books of the fixture work.
