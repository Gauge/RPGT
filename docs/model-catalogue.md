# The model catalogue

How models enter the Self Host catalogue, and how they are described, rated and
prompted. Using a model: [Managed local models](local-hosting.md). The catalogue
models were tuned and checked on real Japanese → English lines.

## Goal

A user with no AI setup at all can install RPGT, pick a model from a short
list and translate a game. The app does the rest: it downloads the model and
the server, runs it, and stops it again.

- **No models in the app download.** Models come from a **fixed catalogue** we
  hand-pick. The app downloads and manages them itself.
- The catalogue includes CPU-capable models and options for machines with a
  capable GPU. Admission follows the category wins below.
- **The GPU is detected and used by default.** Automatic prefers a discrete
  card with the most usable VRAM and favors CUDA when a card supports both
  backends. Select **CPU only** to use system memory.
- **Each model gets its own prompt profile.** Prompting is tuned per model.
  One prompt for every model leaves performance on the table, and very small
  models are the most sensitive to it.
- **The server is llama.cpp** (`llama-server`), run as a managed helper
  process. We do not write an inference engine.

## Catalogue

The catalogue is data embedded in the binary. Each release pins one set of
models and one llama.cpp build. The app never fetches a catalogue from the
network, so the set a release was tested with is exactly what its users get.

Add entries to [`catalogue/models.json`](../catalogue/models.json) under
`models`. Keep the top-level `version` at 1 while the schema is compatible.
Use the synthetic fixture as a field reference. Its `fixture: true` flag keeps
it out of the picker and prevents managed downloads. Omit that flag for a
release model.

| Fields | What to record |
|---|---|
| `id`, `display_name`, `tier` | A unique lowercase hyphenated ID, a picker label and `any-device` or `high`. |
| `download` | The GGUF filename, HTTPS URL containing the immutable commit revision as a path segment, the same revision in `revision`, exact `bytes` and lowercase `sha256`. |
| `licence` | The licence `id` and a one-line `reason` it permits RPGT to download and run this quantization. Optional `terms` (one line: conditions such as registration or revenue limits) and `url` (HTTPS). A licence with `terms` must be accepted before its first download: the app asks in a confirmation (from the Translator page, the game page or first-run setup), and `rpgt models download` asks on the terminal or takes `--accept-licence`. The acceptance (licence, terms, link and date) is kept in the settings under `accepted_licences`, and RPGT asks again only when the terms or link change. The check sits where every model fetch passes (also a missing file that Translate, Improve, Auto fix or Test would fetch): an unaccepted licence stops the fetch with a pointer to the Translator page or `rpgt models download <id>`. |
| `minimum_ram_bytes`, `minimum_vram_bytes`, `recommended_vram_bytes` | Measured memory requirements in bytes. Use zero minimum VRAM for CPU-capable `any-device` models and a positive minimum for `high`. Recommended VRAM must meet or exceed the minimum. |
| `context_length`, `prompt_profile` | Model context length in tokens and the ID of its embedded prompt profile. |
| `benchmarks` | Historical measurements with canonical `source` and `target` keys, `format_pass_rate`, `chrf`, `seconds_per_string` and `host`. |
| `replaced_by` | Optional: the catalogue ID that replaced this model. A replaced model is no longer downloaded and is listed only where its download is already complete, so a user who has it keeps using it; a fetch names the replacement instead. It cannot be a recommendation. |
| `speed` | An optional GPU reference with `gpu_lines_per_minute`, `gpu_slots`, `model_bytes`, `one_slot_vram_mib`, `vram_mib_per_slot` (extra per slot), and optional `gpu_one_slot_lines_per_minute` and `gpu_bandwidth_gb_per_second` (960, an RTX 5080, when absent). Optional `cpu` holds `lines_per_minute`, `threads`, and `memory_channels` for the CPU run. |
| `pair_evidence` | One row per directed pair with canonical `source` and `target` keys, `host`, `synthetic` measurements and optional `human` measurements. Each measurement contains attempted, accepted, complete and reference-complete line counts, first-reply code checks and failures, chrF2 and lines per minute including recovery. Optional `quality_score` (0–100) is the composite shown in the table. |
| `endpoint_aliases`, `additional_files` | Optional: names a Local or External server may use for the same model, and further pinned files for a model that is more than one file. |

Measure `one_slot_vram_mib` from device allocations. A GGUF can include
weights that stay in host memory, so its on-disk size can exceed the GPU
footprint. `model_bytes` still matches the download pin exactly.

The picker and runtime use total detected memory to choose placement. A GPU
can run a high-tier model at its minimum VRAM, or an any-device model at its
recommended VRAM. A GPU fit with limited headroom gets a warning. With
insufficient or unverified VRAM, or when GPU use is off, the runtime falls
back to CPU. Reported system RAM below the model minimum rules out CPU use.
If RAM detection fails, the app reports that it could not verify the fit.

A release model needs benchmark evidence over the tested language set and has
to keep placeholders intact under constrained output. A pair-specific model
(its prompt profile lists `directions`) needs evidence only for those pairs.
For another pair the model lists stay complete: such a model is shown last and
greyed out, with "Translates only Japanese → English", and its Download, Use
and Test actions are disabled (its details and licence stay readable). The
Translator page and the game page warn when the model in use does not
translate the current pair; Translate, Improve and `rpgt models test` refuse
such a pair before the model is loaded, naming the pairs it does. The check
before Translate uses the model's own direction, with two invented lines per
language from the synthetic test set (a dialogue line and one with two
colour codes), so a Japanese → English model is checked in Japanese.

### Native request shapes (dedicated translation models)

A dedicated translation model translates RPGT's instructions as if they were
game text. Its prompt profile can carry a `request` block instead, and Translate
then sends only the line as the user message (no system prompt) and the model's
options as `chat_template_kwargs`; the GGUF's own chat template builds the prompt.

| `request` field | Meaning |
|---|---|
| `model_card` | Where the shape is documented (HTTPS). |
| `input` | `text`: one line per request (`batch_strings: 1`, `output_constraint: none`), the reply is the translation as plain text. `json-array`: the user message is the JSON array of lines and the reply an array (needs an array constraint). |
| `template_kwargs` | Options sent with every request; `{src}` and `{tgt}` become the model's language codes. |
| `language_codes` | The model's code per canonical language key. |
| `context_kwarg` | Optional: the option that receives neighbouring lines (`adjacent_chars_per_string` caps them). |
| `glossary_kwarg` | Optional: the option that receives the line's terms as `[{"source", "target"}]`. |
| `user_template` | Optional: the user message the model card asks for, around the line (`{text}` once; `{src}` and `{tgt}` become the language codes, here full English names). With it, `template_kwargs` can be empty: nothing then needs `chat_template_kwargs`, so the profile works on any chat endpoint without the native-template probe, and the GGUF's own template renders the turn. |
| `marker_retry_template` | Optional: the card's frame for a re-ask of a line carrying `§N§` markers after its first answer failed (Hy-MT3's "delimiters" prompt). The first request keeps `user_template`. Needs `user_template`. |

The `§N§` markers, the single-line recovery ladder and every program check stay
the same; the ladder's re-asks use the same native shape. Record the data and
licence check in the same change. Run `cargo test runtime::catalogue` to
validate the embedded files, profile references, pins and tiers.

## Catalogue policy: general models first, rated per language pair

`catalogue/recommendations.json` maps language pairs and GPU tiers to model
IDs. For Japanese → English, PLaMo 3 Translate 0.8B is the recommendation
for the CPU, integrated graphics or GPUs below 3.5 GiB. PLaMo 3 Translate
2B is recommended from 3.5 through 8 GiB, including 8 GB cards that report
slightly less. For GPUs above 8 GiB the pick is Index-Translate 9B.
Recommendations fall back through the smaller tiers if a model cannot fit.

For Japanese → Simplified Chinese, Korean, Spanish, Russian, French and German,
and English → those six and Portuguese, GPUs with 3 to 6 GiB and integrated
graphics get Hy-MT3 1.8B. Larger GPUs get Index-Translate 9B. Smaller GPUs and
PCs without a usable GPU get Index-Translate 2B.

For other pairs and before a pair is known, the wildcard row keeps
Index-Translate 9B for GPUs that have more than 6 GiB of dedicated memory
and can fit it, and Index-Translate 2B otherwise. A GPU the probe cannot
classify counts as discrete. The recommendation only affects what the app
suggests. Your selected model stays in use until you change it.

- **Category winners are included** (2026-11-23; replaces the
  earlier "at most about 3 + 3" cap). Any model that wins a category, after it
  has been fully optimised (prompt profile, quantisation, batch size, parallel
  slots, output cap), joins the catalogue. Categories: a language pair, a
  hardware tier (CPU only, 8 GB GPU, 16 GB GPU), or the fastest model that meets
  the measured "good enough" bar. A model that wins no category is not added, and
  an incumbent that no longer wins any category is retired.
- **Every setting is tuned, per model**. "Fully optimised"
  means each catalogue model's profile comes from a recorded tuning sweep
  over all the settings we control, not inherited defaults: sampling
  (temperature, including greedy; top-p, top-k, min-p; repetition, presence
  and DRY penalties), prompt shape (native prompt vs batched JSON, system
  prompt wording, few-shot examples, glossary and context size), output
  constraint (JSON array schema or not), batch size and characters,
  the output cap, and server settings (context per slot, slots, batch and
  micro-batch, flash attention, KV cache type, CPU threads). The objective is
  accuracy first (graded meaning, chrF, failures, codes), then speed. The
  sweep and its results are recorded with the profile.
- **Sorted for the user.** The Self Host list and `rpgt models --pair` sort by
  quality score, then speed on this PC. Models that don't fit this PC come after
  the ones that do, and models that don't translate the pair come last. The
  recommendation badge follows `catalogue/recommendations.json`.
- **Rated per pair.** Every entry carries benchmark evidence per tested
  language pair, and the Translator page shows each model's strength *for the
  pair the user selects* (Good / OK / Poor), with weak pairs flagged by the
  yellow **!** and the reason.
- **Coverage goal.** Every tested language pair (CONTRIBUTING B5) must have at
  least one catalogue model rated **Good** for it. While a pair has none, the
  model search continues: download and benchmark more candidates until the gap
  closes.
- **Specialist admission rule.** A model that is strong only on some pairs is
  admitted only if every general model is weak on a pair that matters *and* the
  specialist clearly beats them on the benchmark. It then appears as an ordinary
  row with a "Best for <pair>" badge, never as a new category.
- **Recommendation follows the user.** The recommendation uses the selected
  pair and translation device. The source defaults to the most common known
  source language in the library and the target defaults to the configured
  target language.
- **Later, optional:** an "Auto (best per language pair)" translator that routes
  each pair to its best model, built on the same per-pair data. Not planned
  until the catalogue proves it is needed.

### Language-pair ratings

Apply the three thresholds in a row to each dataset. The same thresholds
apply to every model and direction, including a synthetic test of a Local
or External model. If a human-reference sample exists, the pair takes the
lower of the two ratings.

| Rating | Minimum chrF2 | Minimum acceptance | Minimum completeness |
|---|---:|---:|---:|
| Good | 38 | 95% | 85% |
| OK | 25 | 85% | 70% |
| Poor | Below the OK threshold in any column | | |

Acceptance counts translated, kept and safe partial lines and divides by
all attempted lines. Completeness counts accepted lines the language
checker classifies as complete and divides by the number of complete
verdicts on the corresponding reference translations. Cap the result at
100%. When the reference count is zero or unavailable, divide by all
attempted lines. This compares aggregate counts on the same sample. It
lets the checker abstain on short labels or neutral text without making
those abstentions a requirement for Good. An explicitly retained,
source-script name does not count as source prose in either measurement.
The rating tooltip and CLI test report give the raw counts alongside the calibrated
percentage when the reference score differs from a perfect score.

chrF2 gives failed lines zero. Code integrity counts the first correctly
sized batch replies before single-line recovery. Both use the original
sample. Report code integrity and speed alongside the rating.

A model shows a composite quality score when the held-out benchmark produced
one for the pair. A pair without any evidence is shown as unrated.

### Speed estimates

- **GPU estimate.** Scale the reference GPU's rate by nominal memory bandwidth. A
  small adapter table covers common GPUs. For unnamed or unlisted adapters,
  use a VRAM-class approximation. Prefer the catalogue's optimized timing.
  Older entries use the earlier capped timings where available, then the pair's
  synthetic timing.
- **Fit and slots.** Subtract the one-slot footprint from free VRAM and apply
  the same reserve, RAM check and tested slot counts as the server. Allow about
  1 GiB of desktop usage when the driver cannot report free VRAM. A measured
  single-slot rate determines how throughput scales between slot counts when
  available. A paired slot measurement provides that factor for Index-Translate 9B. Leave less than
  the reserve and the estimate drops for memory contention. Insufficient free
  VRAM for one slot incurs a large penalty and a warning. If total VRAM is
  below the model requirement, the estimate follows the runtime's CPU fallback.
- **CPU estimate.** Start from the catalogue's measured CPU rate and thread
  count, scaling for usable cores and the processor class's approximate
  memory channels. Older entries use the earlier CPU timings for Hy-MT2 1.8B and
  Index-Translate 2B. Where CPU measurements are missing, use a rough
  memory-bandwidth ratio against the GPU timing.
- **Calibrating other estimates.** Use runs with at least 50 accepted lines
  and 10 seconds of translation. Exclude CPU runs with fewer available
  threads than at hardware detection or less than half their expected
  throughput, which are signs of throttling. Divide the run's rate by the
  uncorrected estimate for its model, pair and backend under normal memory conditions
  (total RAM and total VRAM minus the desktop reserve). Clamp the ratio to
  0.5–2.0. Average ratios on the same GPU and backend, or the same CPU model,
  then multiply the remaining estimates by that
  average. Each accepted line adds weight, up to 2,000 per model, and that
  weight halves every 30 days. Older speed records without sample weights
  still supply their model's measured value when the device is identifiable.
  Older GPU records keyed by name still count when exactly one detected GPU
  has that name and the backend matches. The next completed run for that
  model upgrades the existing row with the GPU ID. Name-only records stay
  unused when multiple GPUs share the name. A calibration record stores the
  ratio, weight and update time alongside the model ID, pin, backend,
  processor label, optional GPU ID and rolling rate.

## Prompt profiles

Add profiles to [`catalogue/prompt-profiles.json`](../catalogue/prompt-profiles.json)
under `profiles`. Keep the top-level `version` at 1 while the schema is
compatible. Give each profile a unique hyphenated lowercase ID and reference
it from the model's `prompt_profile` field.

- Write the model's system prompt in `system_prompt` using `{src}` and `{tgt}`
  for the language names. Describe how the model must preserve numbered
  placeholders and preserve the order and pairing of formatting markers.
  The translation code supplies the JSON input and the per-batch instructions.
- Set `sampling` with `temperature`, `top_p`, `top_k`, `min_p` and
  `repeat_penalty`. Set `batch_strings` and `batch_chars` for the measured
  batch limits. A profile can also set `sampling.dry` to discourage repeated
  token sequences using a multiplier, allowed overlap length and lookback.
- Set `context_budget_tokens` to the server context size to use for the job,
  at most the model's `context_length`. This window holds the input and
  generation. Set `context_budget_chars` to cap supplementary context across
  each batch. Under `context`, cap the number of glossary entries, game names
  and accepted translations and the adjacent characters per string. Use zero
  to omit a block. For single-string recovery, the adjacency limit also
  applies and the completeness reminder is still sent when needed. Set
  `no_context_shift` when a measured profile needs llama-server to stop
  at the context limit. Set `kv_unified` when a multi-slot profile uses a
  smaller per-slot context budget (`context_budget_tokens`) and needs
  llama-server's shared KV pool (`--kv-unified`, with at least a 4,096-token
  pool) so occasional long lines can borrow unused slots' context without
  failing.
- Set `translation_only` for models that must only receive translation requests.
  Set `endpoint_model_markers` for recognizable aliases of these models on
  user-provided endpoints.
- Enable `preserve_edge_codes` on a profile when the benchmark supports it.
  The app retains leading choice conditions and position codes, and timing
  codes at either edge. It restores their original bytes after translation
  and checks all decoded codes before saving.
- Enable `single_output_guard` only after measuring accepted output lengths
  for a non-reasoning profile. It caps a plain one-line recovery request at
  four times its source token count plus 64, with a minimum of 96. A reply
  that hits the cap is discarded and the model gets one retry with a higher
  repetition penalty.
- Set `batch_output_multiplier` only after the batched accuracy comparison
  qualifies a non-reasoning profile. See
  [how the harness sets the limit](harness.md#sizing-and-recovering-a-batch).
- Set `reasoning_used` to match how the profile runs. `reasoning_off: "none"`
  uses the model's default. Use `"template"` to send
  `chat_template_kwargs.enable_thinking: false`, or `"budget"` to send
  `thinking_budget_tokens: 0` for a template with reasoning tags. Verify the
  chosen switch with the model before recording evidence.
- Set `output_constraint` to `"exact-array"` or `"array"`. The pinned
  llama-server b12627 accepts native `json_schema` on a chat completion.
  RPGT sends a root array of strings. With `"exact-array"` its `minItems`
  and `maxItems` are the current batch length, including when recovery splits
  a batch; with `"array"` the length is free (1 to the batch length plus 2),
  so a model that slips by a line gives a wrong count, which recovery then
  handles, instead of padding or merging answers to fit. Index-Translate 2B
  uses `"array"`; keep `"exact-array"` unless a model measures better without
  the count. Numbered-line and plain-text
  recovery keep their own formats. Use `"none"` to measure unconstrained
  output in a benchmark. On HTTP 400 RPGT logs the demotion, retries the
  same prompt without the schema, and disables the constraint for the rest
  of the job. The usual code, chatter and language checks still run.
  [Pinned llama-server documentation](https://github.com/ggml-org/llama.cpp/blob/b12627/tools/server/README.md)

A profile supplies sampling, reasoning, and the default batch size. The
catalogue profiles were tuned and checked on real Japanese → English lines;
a profile change needs measured results on real lines.
