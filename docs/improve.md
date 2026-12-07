# Improving a translation (in the editor, and lines Translate couldn't do)

Decisions (2026-11-22):
- There is **one translation method**. **Translate** does every line in one pass, with the [batched method](harness.md).
- The separate Fast / Heavy choice is removed.
- A slower, more careful process, **Improve**, re-checks individual lines in the advanced editor (**Improve** on a line). This document owns its design.

**"Improve text on screen" and its F8 key were removed**: in use it did not
reach the text players wanted translated, and Auto fix covers that better.
[Auto fix](live-translation.md#auto-fix) replaces it while playing.

**One model does everything** (decided 2026-11-27). The separate **Improve
model** setting and Translate's finishing step that used it are removed. The
model selected under **Translator** writes and judges Improve's candidates,
translates, and retries failed lines in Translate and Auto fix. It can be
changed at any time, even mid-translation
([Switching models](live-translation.md#switching-models)). On an 8 GB
laptop the 2B translator and the 9B Improve model swapped for every Auto fix
retry and every finishing step, about 20 seconds each.

## Why not a whole-game second pass

The Heavy pass was measured on the reference game. Translated with Index-Translate 9B:
- it added 1 h 15 min to a 22 min translation;
- it changed 3.5 % of lines;
- in a graded sample of changed lines it made 6 better, 3 worse and 31 no different.

Re-checking every line is mostly wasted work, and an unguided second opinion is often a sideways move. Improve spends the effort only on the lines a person picks in the editor (or names on the command line), with much more context, and the player chooses which suggestions to use.

## The process

For each line:

1. **Gather context**, all from data RPGT already has; no model call is needed:
   - the scene: up to about a dozen lines before and after, with their current translations, the speaker, and the map or menu it is on (the scene index);
   - the game's names: actor, class, item, skill, state, enemy and map names whose source appears in the line, each with its current translation. This replaces Heavy's model-built glossary, which took 37 minutes on the reference game;
2. **Write candidates** with the selected translator. The scene's earlier lines go in as a conversation (source as the user turn, accepted translation as the assistant turn), followed by the line itself. This gives the translator what the batch pass lacked: who is speaking, to whom, and what was just said. It produces two candidates with different sampling.
3. **Check** every candidate with the existing checks:
   - codes intact;
   - written in the target language;
   - complete;
   - not an echo of the request;
   - no text copied from other lines;
   - names consistent with step 1.

   Candidates that fail are dropped.
4. **Judge.** The selected translator judges its own candidates. There is
   no model swap. A Local or External model must support a JSON schema to
   judge. Every verdict is schema-constrained and validated before it can
   select a candidate. A translation-only model (Index-Translate, or a
   connection marked `endpoint_translation_only`) does not judge.
5. **Result.**
   - **In the editor:** **Improve** puts the suggestion into the **TRANSLATION**
     box. Edit it if needed and press **Save** to keep it, or leave without
     saving to keep the current translation.
   - When the translator cannot judge, Improve fills in the first validated
     candidate. It still isn't saved until you press **Save**.
   - The editor can suggest a change to manual and reviewed lines for the
     user to consider. The unattended command line protects them.
   - Activity records suggestions, kept lines, failures and accepted changes.

Provenance: an accepted result is saved with pass `improved` and the translator and judge models. It outranks a plain translation; manual and reviewed entries still outrank it (see [`cache-format.md`](cache-format.md)).

## Lines Translate couldn't do

Decisions (2026-11-27; this replaces the 2026-11-25 finishing step).

**Translate** asks every line without a usable translation: lines that
failed or were refused, and incomplete ones (a partial best attempt with
source-language words left). Inside a run, a line whose batch answer fails a
check goes down the recovery ladder (asked again alone, with the same
model). A line with a usable, reviewed or hand-edited translation is never
asked by a plain Translate, so pressing **Translate** again retries exactly
the lines still left.

When lines are still left at the end, the game page reports them: *"Translated,
N lines are still untranslated"*, lists the first few, and offers **Translator
settings** and **Open editor**. There is no
automatic second model.

An incomplete line keeps its partial attempt until an answer passes every
check. A change to an existing translation is never applied by Translate's
gap-filling run; it stays a suggestion, through the editor (or **Translate
everything again**).

## Decision after measurement (2026-11-22)

The Improve study measured all variants. None met the target of fewer than 1 change in 20 being worse. The judged variant (B, Gemma 4 12B) was the most reliable: in a graded sample, 7 changes were better and 2 worse. **Improve therefore suggests and the user decides** in the editor. Automatic application is re-measured once the character sheet (pronouns) feeds Improve. It is enabled only if it meets the target.

Auto fix does not change an existing usable translation either: it only asks
lines with no usable answer, exactly like Translate's gap-filling run.

## Command line

```sh
rpgt improve <game> --line <location-or-hash> …
rpgt improve <game> --line <location-or-hash> … --apply
```

Use the location, location hash or unique source hash from
[`rpgt edit --list`](editor.md). The command prints each result and its reason.
`--apply` runs unattended. It applies only a candidate preferred by a judge
and protects manual and reviewed lines. Results go to the live table during a
monitored session. Otherwise the command injects them into the working copy.
