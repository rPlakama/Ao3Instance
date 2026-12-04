# ADR-0009 — On-demand translation (inference API or local open-source model)

- **Status:** Accepted (2026-12-03)
- **Date:** 2026-12-03
- **Related:** ADR-0002 (access posture), ADR-0005 (write safety), ADR-0007
  (host-provided runtime service), `docs/security-standards.md` (T4, T5, T11),
  `docs/translation-options.md`

## Context

The owner reads works whose declared language is not their own and asked for a
**Translation** preferences tab: the source language must be the one AO3
declares for the work, the target language must be selectable, and the engine
may be either an inference API (NanoGPT, Google AI Studio/Gemini, Claude,
OpenCode, any OpenAI-compatible endpoint) or a **local open-source translation
model**.

Two constraints shape the design. AO3Instance is offline-first and
single-operator: cached works must stay readable without a network, and nothing
may leave the host without a deliberate action. And the archive's terms and the
project's own access posture (ADR-0002) treat the app as a user agent: no
background work, no crawling, no bulk prefetch.

Sending fan fiction to a hosted model is also a privacy decision: chapter text
can contain adult content, personal names and unpublished writing, and free
tiers may retain or train on it.

## Decision

1. **Source is AO3's declared language.** The work page's `dd.language` text
   (`works.language`) is the source hint. It is never inferred from the browser
   or from the reader's locale. When AO3 does not declare one, the provider is
   asked to detect/translate (`auto` for LibreTranslate, an explicit
   "translate from the source language" instruction for LLM engines).
2. **The target language lives in preferences.** A curated table of ~75 targets
   maps AO3 display names, BCP-47 tags and per-engine codes (LibreTranslate uses
   `pb` for Brazilian Portuguese and `zt` for Traditional Chinese). A work
   already in the target language is not translated; the reader says so.
3. **Two configuration families, three wire protocols.**
   - *Inference*: OpenAI Chat Completions (NanoGPT, OpenCode Console,
     Anthropic's documented OpenAI-compatible layer, OpenRouter, custom) and
     Google Gemini `generateContent` (AI Studio keys).
   - *Local*: OpenAI Chat Completions against a loopback model server (Ollama,
     llama.cpp, LM Studio, vLLM) or the LibreTranslate REST API.
   Presets carry an endpoint default, a family and a model **hint**; model ids
   are free text because provider catalogs change weekly. Nothing is downloaded
   or started by the app — local engines are host-provided services, the same
   posture as FlareSolverr (ADR-0007).
4. **On-demand, explicitly triggered.** Starting a translation is a `POST`
   (`/read/{id}/translate`); `GET` requests only render text that is already
   cached. One job runs at a time; the progress page polls with `meta refresh`
   and can be cancelled. Each translated block is stored as soon as its batch
   completes, so a failure, cancel or restart resumes instead of paying twice.
5. **Cache by content hash, offline rereads free.** The sanitized chapter is
   partitioned into top-level HTML blocks; each block is keyed by SHA-256 of its
   source. A refreshed chapter invalidates only changed paragraphs; repeated
   paragraphs share a row. Translations are stored in SQLite
   (`translation_blocks`), never written back to AO3, and the original cached
   chapter is untouched. `?original=1` always returns the source; cached views
   can auto-show per preference.
6. **Text never travels with AO3 identity.** The translation client has no
   cookie jar, so AO3 session cookies cannot leak to a provider. Redirects are
   not followed, loopback endpoints bypass proxies, responses are size-capped,
   and provider errors are redacted and truncated before they reach HTML or
   SQLite.
7. **Consent and an operator switch.** `AO3I_TRANSLATION=off` disables the
   feature and all egress. Preferences start disabled; the default preset is
   local (Ollama). An inference preset with a non-loopback endpoint requires a
   recorded consent (`consent_at` + `consent_host`, per host), surfaced as an
   explicit checkbox. Plaintext HTTP to a remote host is refused;
   `AO3I_TRANSLATION_ALLOW_REMOTE=1` is the operator opt-in for a local service
   on a container/bridge address.
8. **Secrets at rest.** The provider API key is encrypted with the process key
   and a purpose AAD (`AAD_TRANSLATION`), wrapped in `SecretString` for the
   process lifetime, never rendered back (only "configured"), and redacted from
   errors. No new dependencies: `reqwest`, `serde_json`, `ammonia` and `sqlx`
   already cover the work; form encoding for LibreTranslate is hand-written.
9. **Formatting survives, content wins.** The provider sees sanitized HTML
   blocks with an instruction to keep tags/attributes and translate only text;
   the answer is re-sanitized. Batch answers must echo nonce-delimited segment
   markers, detected and retried when a model drops or merges a segment; when a
   block still fails, the fallback translates its visible text and keeps the
   paragraph wrapper. Machine output is marked as such in the reader with a
   banner and a `lang` attribute.

## Non-goals

- Translating comments, summaries, tags, series or collection descriptions.
- Bulk translation of the library, scheduled translation, or prefetch of works
  the reader has not opened.
- Embedded inference: the app never ships a model, a tokenizer or a Python
  runtime, and no local engine becomes a build dependency.
- Posting translations back to AO3 or attributing them to the original author.
- Per-work overrides of engine/target (the preferences are global, like the
  display skin) and dedicated MT APIs (DeepL, Google Cloud Translation, Azure) —
  they can arrive later as another wire protocol.

## Consequences

- Reading a translated chapter is a deliberate, paid (or CPU-heavy) action; a
  long chapter with a small local model can take minutes, which the progress
  page and cancellation make honest.
- Provider content policies can refuse a chapter (adult content is common on
  AO3); the error names the refusal and suggests a local engine. Nothing is
  cached from a refusal.
- Translation quality is the provider's; the app only guarantees structure,
  caching, redaction and the original's availability.
- Cache growth is bounded by user action and can be cleared from preferences;
  the run ledger (200 rows) records blocks/characters/latency without text.
- A provider catalog change never breaks defaults because no model is hardcoded;
  it only makes the hint stale, which the free-text field absorbs.
