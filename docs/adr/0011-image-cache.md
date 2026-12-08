# ADR-0011 — Author-embedded image caching

- **Status:** Accepted (2026-12-08)
- **Date:** 2026-12-08
- **Related:** ADR-0002 (access posture), ADR-0004 (EPUB source), ADR-0010
  (EPUB library), `docs/security-standards.md` (T5, T13)

## Context

AO3 does not host work images: chapter HTML embeds `<img src="…">` URLs pointing
at arbitrary third-party hosts (image CDNs, personal sites, meme hosts). The
reader rendered those tags inside the chapter iframe, so an online browser
loaded them directly, and an offline copy lost every picture. The EPUB library
(ADR-0010) had the same hole: EPUB 3 does not permit remote image resources, so
the packager dropped images to keep packages valid.

The owner asked for image support and an image cache. That needs decisions in
three areas:

1. **Egress.** Fetching arbitrary image URLs is a new kind of network traffic:
   it goes to hosts the operator did not configure, and a malicious URL must not
   turn the server into an SSRF proxy.
2. **Privacy.** AO3 identity must not travel to image hosts. The browser sends
   no AO3 cookies to a third-party image host; the server must behave the same.
3. **When.** The project's posture (ADR-0002) is user-initiated, one request at a
   time, no crawling. A work with ten images must not delay the reader response
   by the image downloads.

## Decision

1. **Cache, don't mirror.** One row per normalized image URL in the existing
   SQLite database (`images`, keyed by `sha256(url)`, with the sniffed media
   type and bytes). `migrations/0016_images.sql` adds the table. The cache is
   insert-once: images are local reading copies, not a revalidating mirror.
2. **User-action follow-up, bounded.** When a work is cached or refreshed — and
   when an already-cached work is opened, which retries missing images — a single
   background job collects the `<img src>` values from that work's cached
   chapters and notes, fetches only the missing ones, stores them, and then
   re-exports the work's EPUB books. The reader response is never blocked on an
   image host, and no other work is touched. `AO3I_IMAGE_CACHE=off` is the kill
   switch.
3. **One at a time, spaced.** Image jobs are serialized (`AppState::image_jobs`)
   and sleep `AO3I_MIN_SPACING_MS` between network requests, like the AO3
   client. This is the same "one request in flight" property ADR-0002 asks for.
4. **SSRF guard.** Only `http`/`https`; no userinfo; remote hosts only on ports
   80/443. The hostname is resolved first and *every* address must be public —
   loopback, RFC 1918 private, link-local, CGNAT, documentation, benchmarking
   and reserved ranges are refused. The request is then pinned to a validated
   address so DNS rebinding cannot move it after the check. Redirects are
   followed manually (max 3), with each hop re-validated.
5. **No AO3 identity.** Images are fetched with a separate reqwest client that
   has no cookie store and never touches the AO3 session. Requests carry the
   honest `AO3I_USER_AGENT` and the AO3 work URL as `Referer`, which is what a
   browser would send. Response bodies are capped at 8 MiB, streamed with a hard
   cap, and accepted only when their magic bytes are PNG, JPEG, GIF or WebP.
   HTML/JS/SVG responses are rejected, so the cache never stores a page.
6. **Caps.** At most 50 images and 32 MiB per work per run. Failures are logged
   per cache key (not the URL, which may contain a token) and never abort other
   images or the work's export.
7. **Reader serves locally.** Cached images are referenced as `/images/<sha256>`
   in chapter HTML (the sanitizer rewrites the `src` attribute); the route serves
   the stored bytes with the sniffed `Content-Type`, `nosniff`, an immutable
   cache header and a `default-src 'none'` CSP. Uncached images keep their
   remote URL, so the reader degrades exactly as before. The chapter iframe CSP
   gained `'self'` for this route.
8. **EPUB embeds bytes.** The packager receives `raw URL → EmbeddedImage`
   (cache key, media type, bytes), rewrites cached `<img>` tags to
   `images/<sha256>.<ext>`, adds the files to the ZIP and the OPF manifest, and
   drops images that are not cached. Packages stay self-contained and valid.
9. **Testing escape hatch.** `AO3I_IMAGE_ALLOW_LOCAL=1` bypasses the public-IP
   and port checks for loopback mock servers in tests. It is documented as a
   test/development switch and never enabled by default.

## Consequences

- Offline reading and EPUBs now keep chapter images, including images from hosts
  that are slow or unreachable later.
- The server's IP is exposed to the image hosts referenced by works the user
  opens — the same exposure the browser had, now from the instance. Caching can
  be disabled, and images are never fetched for works that were not opened.
- A work with many large images grows the SQLite database; the Library page
  reports count and size, and the operator can vacuum/delete rows manually until
  a GC policy exists.
- Hotlink-protected images, SVG-only images and hosts that require JavaScript or
  cookies will not be cached; the reader keeps the remote reference and EPUBs
  omit them.
- Because egress now reaches third-party hosts, the security threat model needs
  the T5 amendment and T13 (image fetcher SSRF/privacy) recorded in
  `docs/security-standards.md`.

## Test

- Unit: URL extraction/normalization (`absolute`, `//host`, `/path`, `data:`
  skipped, credentials rejected), sha256 keys, magic-byte sniffing for the four
  accepted formats, private/reserved address matrix, port and scheme refusal
  without any network request, store round-trip and insert-once.
- Integration (`tests/images_cache.rs`): a mock work with one valid image and
  one non-image URL is cached; only the valid image is stored and fetched once
  without a `Cookie` header; the reader rewrites it to `/images/<key>` while the
  other keeps its remote URL; `/images/<key>` serves the exact bytes with
  `image/png` and immutable caching; a 404 for unknown/invalid keys; the EPUB is
  re-exported with `OEBPS/images/<key>.png` plus a manifest item and drops the
  non-image; an offline read still renders and serves the image; `AO3I_IMAGE_CACHE=off`
  produces zero image requests. `tests/epub_library.rs` stays green.
- Manual: the generated EPUB is validated with epubcheck (0 fatals / 0 errors /
  0 warnings) and the image bytes are a real PNG.
