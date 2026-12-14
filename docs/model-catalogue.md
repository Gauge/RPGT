# The model catalogue

Code entry points: `crates/core/src/runtime/catalogue.rs`, `crates/core/src/runtime/translator.rs`, `crates/core/src/runtime/speed.rs`, `catalogue/models.json`

How models enter the Self Host catalogue, and how they are described, rated, and prompted. For using a model, see [Managed local models](local-hosting.md). Catalogue models are tuned and verified on real Japanese → English lines.

## Goal

Users with no AI setup can pick a model from a short list and translate a game; RPGT downloads the model and `llama-server` (llama.cpp), runs it, and stops it again.
- No models ship in the app download; the embedded catalogue pins one tested set of models and one `llama.cpp` build per release (never fetched dynamically).
- The GPU is detected and used by default, preferring a discrete card with the most usable VRAM and CUDA over Vulkan when both work. Selecting **CPU only** uses system RAM.
- Each model gets its own tuned prompt profile.

## Catalogue schema

[`catalogue/gender-clues.json`](../catalogue/gender-clues.json) contains the
source-language patterns used to guess [character pronouns](characters.md).

Entries live in [`catalogue/models.json`](../catalogue/models.json) under `models` (`version: 1`). Keep `fixture: true` only on the synthetic fixture; omit it for release models.

| Field | Meaning |
|---|---|
| `id`, `display_name`, `tier` | Unique lowercase hyphenated ID, picker label, and `any-device` or `high`. |
| `download` | GGUF filename, HTTPS URL with immutable commit revision, matching `revision`, exact `bytes`, and lowercase `sha256`. |
| `licence` | `id`, one-line `reason` permitting download/use, and optional `terms` + HTTPS `url`. Models with `terms` require acceptance (GUI dialog, or `rpgt models download` / `rpgt models download <id>` with `--accept-licence`), saved under `accepted_licences`; RPGT re-prompts only if `terms` or `url` changes. Unaccepted licences block any fetch. |
| `minimum_ram_bytes`, `minimum_vram_bytes`, `recommended_vram_bytes` | Measured memory requirements in bytes (`0` min VRAM for CPU-capable `any-device` models; positive for `high`; recommended ≥ minimum). |
| `context_length`, `prompt_profile` | Context window in tokens and embedded prompt profile ID. |
| `benchmarks` | Historical per-pair metrics (`source`, `target`, `format_pass_rate`, `chrf`, `seconds_per_string`, `host`). |
| `replaced_by` | Optional replacement model ID. Replaced models cannot be downloaded or recommended, but remain usable if already downloaded. |
| `speed` | Optional GPU reference (`gpu_lines_per_minute`, `gpu_slots`, `model_bytes`, `one_slot_vram_mib` from device allocations, `vram_mib_per_slot`, optional `gpu_one_slot_lines_per_minute` and `gpu_bandwidth_gb_per_second`, default 960) and optional `cpu` (`lines_per_minute`, `threads`, `memory_channels`). |
| `pair_evidence` | Per-pair `host`, `synthetic`, and optional `human` measurements (attempted/accepted/complete/reference-complete counts, first-reply code checks/failures, chrF2, lines/min including recovery, optional 0–100 `quality_score`). |
| `endpoint_aliases`, `additional_files` | Optional aliases for Local/External servers and extra pinned files for multi-file models. |

**Memory placement:** A GPU runs a `high` model at `minimum_vram_bytes` or an `any-device` model at `recommended_vram_bytes` (warning on tight headroom). Insufficient or unverified VRAM, or disabled GPU, falls back to CPU; RAM below `minimum_ram_bytes` rules out CPU.

**Pair-specific models:** Release models require benchmark evidence over the tested language set and must preserve placeholders. A pair-specific profile (`directions`) needs evidence only for those pairs.

For other pairs, the model appears last and greyed out (*"Translates only …"*) with Download, Use, and Test disabled, while details and licence stay readable. Translate, Improve, and `rpgt models test` refuse unsupported pairs before loading. Preflight checks use two synthetic lines in the model's own direction.

### Native request shapes (dedicated translation models)

Dedicated translation models translate system instructions if sent as chat. A profile with a `request` block sends only the line as the user message (no system prompt) and passes options via `chat_template_kwargs` so the GGUF's template builds the prompt:

| `request` field | Meaning |
|---|---|
| `model_card` | HTTPS URL documenting the format. |
| `input` | `text` (one line per request, `batch_strings: 1`, `output_constraint: none`, plain-text reply) or `json-array` (JSON array in/out with array constraint). |
| `template_kwargs` | Per-request options (`{src}` and `{tgt}` expand to model language codes). |
| `language_codes` | Model code per canonical language key. |
| `context_kwarg` | Optional option for adjacent lines (capped by `adjacent_chars_per_string`). |
| `glossary_kwarg` | Optional option for line terms as `[{"source", "target"}]`. |
| `user_template` | Optional user message wrapper (`{text}`, `{src}`, `{tgt}`); allows empty `template_kwargs` so the profile works on any chat endpoint without `chat_template_kwargs`. |
| `marker_retry_template` | Optional retry wrapper for `§N§`-marked lines after a failed first reply (requires `user_template`). |

The optional profile-level `character_exchange` is supported by native
single-line translation profiles with one matching `direction`. It defines
`he` and `she` exchanges, each with a `source` template containing
`{source}` and a `target` template containing `{target}`. The profiles list
`reserved_tokens` that names must avoid. Both messages count toward
`context_budget_chars` alongside adjacent context. The target name can come
from an earlier request in the same translation run.

`§N§` markers, single-line recovery, and program checks still apply. Run `cargo test runtime::catalogue` to validate embedded files, profile links, pins, and tiers.

## Catalogue policy and recommendations

[`catalogue/recommendations.json`](../catalogue/recommendations.json) maps language pairs and GPU tiers to model IDs (falling back to smaller tiers if a model does not fit; recommendations only suggest—your selection stays until changed):
- **Japanese → English:** PLaMo 3 Translate 0.8B (CPU / iGPU / < 3.5 GiB), PLaMo 3 Translate 2B (3.5–8 GiB, including 8 GB cards reporting slightly less), Index-Translate 9B (> 8 GiB).
- **Japanese → zh-Hans/ko/es/ru/fr/de and English → those six + pt:** Index-Translate 2B (CPU / < 3 GiB), Hy-MT3 1.8B (3–6 GiB or iGPU), Index-Translate 9B (> 6 GiB).
- **Other / unknown pairs:** Index-Translate 9B (> 6 GiB dedicated VRAM and fits), else Index-Translate 2B (unclassified GPUs count as discrete).

Policy rules:
- **Category winners:** Models join the catalogue by winning a language pair, hardware tier (CPU, 8 GB GPU, 16 GB GPU), or speed-at-quality bar after full tuning; models that no longer win any category are retired.
- **Full per-model tuning:** Each profile records a sweep over sampling, prompt shape, output constraint, batching, output guard, and server settings—accuracy first, then speed.
- **Sorting:** The Self Host list and `rpgt models --pair` sort by quality score, then local speed, placing non-fitting models after fitting ones and unsupported-pair models last.
- **Coverage & specialists:** Every tested language pair (CONTRIBUTING B5) should have at least one **Good** model. Specialists enter only if every general model is weak on a pair and the specialist clearly beats them (shown with a *"Best for …"* badge).
- **Defaults:** The recommendation uses the selected pair and device (default source: most common in library; default target: configured target).

### Language-pair ratings

Thresholds apply to each dataset (including synthetic Local/External tests); if a human-reference sample exists, the pair takes the lower rating:

| Rating | Minimum chrF2 | Minimum acceptance | Minimum completeness |
|---|---:|---:|---:|
| Good | 38 | 95% | 85% |
| OK | 25 | 85% | 70% |
| Poor | Below OK in any column | | |

- **Acceptance:** `(translated + kept + safe partial) / attempted`.
- **Completeness:** `accepted complete / reference complete` (capped at 100%; falls back to `/ attempted` when reference count is 0). Retained source-script names do not count as source prose. Raw counts appear alongside calibrated percentages when the reference is below 100%.
- **chrF2** scores failed lines as 0; **code integrity** measures first correctly sized batch replies before recovery. Pairs without evidence show as unrated.

### Speed estimates

- **GPU:** Scales the reference rate by nominal memory bandwidth (adapter table, or VRAM-class fallback), subtracting `one_slot_vram_mib` from free VRAM (reserving ~1 GiB if free VRAM is unreported) and applying server slot/reserve rules. Insufficient VRAM penalizes and warns or falls back to CPU.
- **CPU:** Scales the catalogue's measured CPU rate by usable cores and estimated memory channels (or a rough bandwidth ratio if unmeasured).
- **Calibration:** Runs with ≥ 50 accepted lines and ≥ 10 s (excluding throttled CPU runs) update a clamped (0.5–2.0) rolling ratio per GPU/backend or CPU model, weighted by accepted lines (capped at 2,000/model, half-life 30 days) and applied to uncalibrated models on that device.

## Prompt profiles

Profiles live in [`catalogue/prompt-profiles.json`](../catalogue/prompt-profiles.json) (`version: 1`) under `profiles` with unique lowercase hyphenated IDs:

- `system_prompt`: Uses `{src}` and `{tgt}`; instructs preserving numbered placeholders and marker order/pairing.
- `sampling`: `temperature`, `top_p`, `top_k`, `min_p`, `repeat_penalty`, and optional `sampling.dry` (multiplier, allowed overlap length, lookback).
- `batch_strings`, `batch_chars`: Measured batch limits.
- `context_budget_tokens` (≤ `context_length`), `context_budget_chars`, and `context` caps (glossary, game names, accepted translations, `adjacent_chars_per_string`; `0` omits a block).
- `no_context_shift`: Stops `llama-server` at context limit.
- `kv_unified`: Enables `--kv-unified` (≥ 4,096-token shared KV pool) so multi-slot profiles with smaller per-slot budgets can borrow unused slot context for long lines.
- `translation_only`, `endpoint_model_markers`: Marks translation-only models and aliases for user endpoints.
- `preserve_edge_codes`: Keeps leading choice/position codes and edge timing codes out of the prompt and restores their exact bytes.
- `single_output_guard`: Caps non-reasoning single-line recovery at `max(96, 4 * source_tokens + 64)`; hitting the cap discards and retries once with higher repetition penalty.
- `batch_output_multiplier`: Qualified batch output guard ([harness](harness.md#sizing-and-recovering-a-batch)).
- `reasoning_used`, `reasoning_off`: `reasoning_off: "none"` uses the model default; `"template"` sends `chat_template_kwargs.enable_thinking: false`; `"budget"` sends `thinking_budget_tokens: 0`.
- `output_constraint`: `"exact-array"` (root string array with `minItems`/`maxItems` = batch length), `"array"` (1 to batch length + 2, used by Index-Translate 2B so slips trigger recovery instead of padding), or `"none"`.
  Sent via native `json_schema` on `llama-server` b12627; HTTP 400 demotes and disables the constraint for the rest of the job. [Pinned llama-server docs](https://github.com/ggml-org/llama.cpp/blob/b12627/tools/server/README.md).
