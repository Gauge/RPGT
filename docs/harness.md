# Translation harness: how a model is asked to translate

Translate's first request is the game title (the one the Library shows:
`package.json` `title`, else `System.json` `gameTitle`), alone, with the same
checks as any line. It is cached at once, so the Library can show it while the
rest is translated. A failed title is asked first again on the next run. Empty
titles, titles made only of control codes and the folder-name fallback are
not asked.

Translate assembles requests from the MV/MZ scene index. Conversations,
choice branches, common events and CSV message pages each have separate
batches in command order. Picture, sound and other presentation commands
can connect messages in the same conversation. A common-event call connects
messages only when its commands and nested calls can be classified as
presentation. Speaker labels refer to the zero-based row index
in the system prompt. Applicable pronouns and glossary renderings are
context alongside the unchanged JSON array request. Follow
[Characters and pronouns](characters.md) for precedence and editing.

PLaMo 3 Translate keeps its native single-line request. Its profile can prepend
one user and assistant exchange about a named character. Batch planning selects
the subject and records its name as a dependency. Request preparation looks up
the target name after any earlier batch that translates it. The exchange uses
the same supplemental context budget as adjacent
lines. If space runs out, the exchange is omitted. The answer checks discard
an echo of the exchange before it can be accepted as a translation.

This document owns how a request to a model is shaped: unit of work, context,
code handling, output format and constraints. The model catalogue
lives in [`model-catalogue.md`](model-catalogue.md); the checks that judge an answer
live in [`translation-checks.md`](translation-checks.md).

Several lines go in one request as a JSON array. One line per request with the
scene as chat history, and tags with a grammar, were tried and scored lower on
human references.

## Decisions

1. **Translation concurrency** (2026-11-22). The production pipeline builds
   each batch within a scene. Independent batches can overlap, including two
   batches in the same scene when their prompts only use source text and saved
   metadata. If a batch's speaker or terminology would use a name translated
   by an earlier batch, it waits for that batch to publish; while it waits,
   dispatch looks ahead up to 64 batches for independent work whose reads
   conflict with neither active nor earlier undispatched batches. Results
   reach the cache and live table in scan order, even when a later request
   finishes first. During play, a background publisher handles live writes
   with parallel per-file re-injection and checkpoints the shared cache every
   10 s. Translate coalesces live updates on a 2 s interval. Auto fix publishes
   whenever the publisher is idle, after checking shared-cache precedence.
   Stop, model switch, guest handoff, the title flush and run end flush
   synchronously before proceeding. A run reuses a bounded worker pool and a shared loopback
   HTTP agent for Self Host calls; batch splits and per-row retries share that
   pool up to the current dispatch width. Self Host starts at its hardware-sized
   slot count and steps down only on errors, memory pressure, or a lower
   managed slot limit; external endpoints probe adaptively using output
   characters per second.
   See [managed slot sizing](local-hosting.md#server-lifecycle) and [endpoint
   overrides](configuration.md#expert-translation-overrides) for each backend.
2. **Output length cap: adopted** (2026-11-21), narrowly:
   - **Scope:** only one-line requests to RPGT's own Self Host server, with
     the model's thinking switched off.
   - **Size:** 4 × the source line's tokens + 64, with a floor of 96.
   - **Hitting the cap means a loop, not a translation.** The truncated answer is
     never kept or written. The line is retried once with settings that
     discourage repetition (e.g. a repetition penalty), running on the same
     shared worker pool as other retries and splits. If it loops again, it is
     marked failed with "model repeated itself", which the activity log shows.
   - **Enabled only after the experiment's data confirms the multiplier:** no
     legitimate answer may come near 4 × + 64. If any does, raise the multiplier
     first.
3. **Batch output cap: allowed** (2026-11-23). Runaway batches can fill the
   model context before they stop. Enable a cap per profile only after a
   comparison shows accuracy within the uncapped runs' variation.
4. **External single-line retries** use `max_tokens: 8000` when no smaller
   guard applies (decided 2026-12-02). RPGT discards truncated answers. When
   an HTTP 400 or 422 names `max_tokens`, it replays the request once without
   the limit and remembers the rejection for that connection.

### Sizing and recovering a batch

The candidate limit is `max(128, 4 × source tokens + 8 × rows + 64)`.
The multiplier belongs to the prompt profile. Self Host tokenizes only
the JSON array of masked source rows, which includes their punctuation and
escaping. The eight tokens per row and fixed 64 leave room for answer
framing and shorter strings. Scene notes, glossary entries and system
instructions do not count toward output length. When a qualified catalogue
model is confirmed to answer directly on Local or External, use the source
array's UTF-8 byte count in place of tokenizer counts. Self Host also uses
that estimate if its tokenizer request fails. An endpoint that explicitly
rejects `max_tokens` gets the same request without the cap for the rest of
the run.

When the endpoint reports `finish_reason: length` or at least the requested
number of completion tokens, discard the entire reply before parsing. Split
the request once, retaining each half's source and speaker context. If a half
hits its new cap, the affected rows go through normal single-line validation.
Self Host uses its existing one-line cap and repetition retry. Activity
records each batch cap hit and what recovery does next. The run summary
includes the number of hits. The repetition detectors still check replies
that arrive below the cap.

The profiles and their limits are in the
[prompt profiles](model-catalogue.md#prompt-profiles).

### Validating answers after decoding

Before storing a model answer, Translate checks for a leading JSON separator
inside the decoded string. It strips the separator only if the source has
neither character and the remainder supplies positive target-language evidence,
keeps the control codes and clears a conservative length check. Otherwise it
re-asks the line.

Translate uses the benchmark's visible length ratios for collapsed answers,
with additional evidence such as a single character, punctuation or only a
speaker label. It skips this check for Chinese, Japanese and Korean targets,
where one character can carry a word. An all-caps English echo on a Latin-script
target needs evidence of an untranslated label to trigger a retry. Glossary
terms and compact indicators can still be kept.
