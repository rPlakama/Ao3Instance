# Translation engine options

This page collects the providers the **Translation** preferences tab can drive,
why each one is on the list, and which combinations we recommend. It backs
[ADR-0009](adr/0009-translation.md); the code exposes three wire protocols and
treats model ids as free text because catalogs change faster than releases.

The source language is always the one AO3 declares for the work. You choose a
target language and one engine. Nothing is sent anywhere until you press a
translate button in the reader.

## Two families

| family | what it is | where the text goes | cost |
| --- | --- | --- | --- |
| **Inference** | An LLM API speaking OpenAI Chat Completions or Gemini `generateContent` | The provider's servers (unless you point it at a loopback gateway) | Per token, or a free tier |
| **Local** | An open-source translation model served by Ollama/llama.cpp/LM Studio/vLLM, or LibreTranslate | Only your machine | Your CPU/GPU time |

The default preset is **local (Ollama)**, so turning the feature on does not
silently send chapter text off the host.

## Inference presets

| preset | default endpoint | protocol | notes |
| --- | --- | --- | --- |
| **NanoGPT** | `https://nano-gpt.com/api/v1` | OpenAI Chat Completions | One prepaid key for many models (OpenAI, Anthropic, Google, DeepSeek, Qwen, …). Good default gateway. |
| **OpenCode Console** | `https://opencode.ai/inference/openai/v1` | OpenAI Chat Completions | Also `https://opencode.ai/inference/go/openai/v1` for the Go subscription. Free-tier models only work inside the OpenCode CLI; paid/Go models work from this app. |
| **Google AI Studio (Gemini)** | `https://generativelanguage.googleapis.com/v1beta` | Gemini `models/{model}:generateContent` | Native API with an AI Studio key. Free tier; strong multilingual prose. Safety filters often refuse explicit adult scenes. |
| **Anthropic Claude** | `https://api.anthropic.com/v1` | OpenAI Chat Completions | Anthropic's documented OpenAI SDK compatibility layer. Streams and thinking are not used. |
| **OpenRouter** | `https://openrouter.ai/api/v1` | OpenAI Chat Completions | Same protocol; useful for model comparison and provider fallbacks. |
| **Other OpenAI-compatible API** | *(you supply)* | OpenAI Chat Completions | Groq, Mistral, DeepSeek, xAI, Together, a corporate gateway, a loopback llama.cpp server with an inference preset, etc. |

Model ids are not hardcoded. Examples that were current when this page was
written: `deepseek/deepseek-v4.1-flash`, `anthropic/claude-haiku-5.5`,
`google/gemini-3-flash`, `gemini-3-flash`, `claude-haiku-5.5`. Check the
provider's model list — the preferences page keeps a free-text field on purpose.

## Local presets

| option | how to run it | languages | size | license | notes |
| --- | --- | --- | --- | --- | --- |
| **Google TranslateGemma 4B/12B/27B** | `ollama pull translategemma:4b` (also `12b`, `27b`) | 55 | ~3 GB (4B, q4) | Gemma terms | Purpose-built translation models on Gemma 3. Recommended default for quality per GB. |
| **Tencent Hunyuan-MT / HY-MT1.5 / HY-MT2** | Ollama `maternion/hy-mt2:7b` (also `1.8b`, `30b`), llama.cpp GGUF | 33 | 1.8B–30B MoE | Hunyuan community; Hy-MT2-30B Apache-2.0 | WMT25 winner in most categories; 1.8B is the CPU-friendly option. |
| **Unbabel Tower+ 2B/9B/72B** | llama.cpp GGUF (`mradermacher/Tower-Plus-9B-GGUF`) | 27 (includes pt) | 2B–72B | CC-BY-NC-SA-4.0 | Strong European-language prose; **non-commercial** license, fine for personal reading. |
| **PFN plamo-3-translate 0.8B/2B** | llama.cpp GGUF | 55 | 0.8B/2B | PFN terms | Very light; good on CPU. |
| **NLLB-200 600M/1.3B/3.3B** | CTranslate2-backed server (LibreTranslate can also serve Argos/OPUS) | 200 | 0.6B–3.3B | CC-BY-NC-4.0 | Widest coverage; flatter literary register. |
| **MADLAD-400 3B/7B/10B** | CTranslate2 | 400+ | 3B–10B | Apache-2.0 | Long-tail languages; not a prose specialist. |
| **OPUS-MT (Marian) / Argos** | LibreTranslate | ~45 (pivots via English) | ~60–90 MB per pair | Apache-2.0 / CC-BY-4.0 / MIT | Smallest and fastest; quality below LLM-based translation. |
| **LibreTranslate** | `pip install libretranslate && libretranslate --load-only en,pt` | ~45 | model packs on disk | AGPL-3.0 / MIT | One loopback REST service; batch `q` array, `format=html`, glossary, auto-detect. |

Not on this list: SeamlessM4T v2 (speech-oriented, 96 languages), Qwen-MT and
DeepL/Google Cloud/Azure (dedicated APIs — a future wire protocol, not a v1
requirement).

## Recommended combinations

| situation | engine | settings |
| --- | --- | --- |
| Chinese → English, local (recommended) | Ollama / llama.cpp + Tencent `HY-MT2` | preset `ollama`, endpoint `http://127.0.0.1:11434/v1`, model `maternion/hy-mt2:7b` (or `30b` / `1.8b`); one paragraph per request |
| 16 GB+ GPU, general local prose | Ollama + `translategemma:4b` (or `12b`) | preset `ollama`, endpoint `http://127.0.0.1:11434/v1`, model `translategemma:4b`; one paragraph per request |
| CPU-only, still decent | Ollama + `maternion/hy-mt2:1.8b` | same endpoint; one paragraph per request |
| Low-RAM host / simplest setup | LibreTranslate | preset `libretranslate`, endpoint `http://127.0.0.1:5000`, `--load-only en,<target>`; one paragraph per request |
| Best quality, paid | NanoGPT or OpenCode with a strong model | preset `nano-gpt`/`opencode`, key, model id; chunk 4000 |
| Free tier | Google AI Studio | preset `gemini`, AI Studio key, `gemini-3-flash`-class model; expect refusals on explicit content |
| Claude already paid for | Anthropic | preset `claude`, key, `claude-haiku-5.5`-class model |

If a chapter is refused by a hosted provider, retry with the local engine. The
preferences keep one engine at a time; switching engines does not delete the
other engine's cached blocks, so you can compare later.

## Setup quick reference

```sh
# Ollama (local)
ollama pull translategemma:4b
# endpoint: http://127.0.0.1:11434/v1   model: translategemma:4b

# llama.cpp server (local)
llama-server -m Tower-Plus-9B-Q4_K_M.gguf --port 8080
# endpoint: http://127.0.0.1:8080/v1    model: the name llama-server prints

# LibreTranslate (local)
pip install libretranslate
libretranslate --load-only en,pt
# endpoint: http://127.0.0.1:5000      model: (ignored)
```

NixOS can provide the same services as host services; none of them is a build
dependency of AO3Instance. Keep them on loopback. A container/bridge address is
accepted only with `AO3I_TRANSLATION_ALLOW_REMOTE=1`, and never expose the local
inference/LibreTranslate port to a network: the services enforce no
authentication by default.

## Privacy, cost and quality caveats

- **Free tiers are not private.** Several providers train on free-tier traffic or
  retain it for abuse monitoring. Use a paid zero-retention plan, a
  no-training gateway, or the local family for explicit/personal work. The
  preferences page records consent per inference host; changing the host
  requires a new confirmation.
- **Adult content is frequently refused.** Hosted safety filters are the most
  common failure; the job page names the refusal and suggests a local engine.
- **Cost is per character, once.** Translated blocks are cached by content hash
  and rereading offline is free. Clear the cache from preferences to free space
  or force a retranslation. The run ledger shows blocks, characters and latency,
  not text.
- **No benchmark claim.** The ordering above combines language coverage, model
  size, licenses and public reports; literary quality is subjective. Try a
  paragraph or two with "Save & test translation" before translating a long
  chapter.
- **Local models translate one paragraph per request.** No multi-segment
  markers are sent to local engines, and each completed paragraph is cached
  immediately so progress updates and cancellation/resume happen paragraph by
  paragraph. Local models are slower on CPU; the progress page refreshes every
  two seconds and can cancel between requests.
