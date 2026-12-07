# Translation checks

RPGT checks the model's answer before saving a finished translation. The
injector separately checks the decoded cache value for structure, control codes,
and chatter before writing it to a working copy. Cache entries still use the SHA-256 of the original, unmasked UTF-8 string.

## Control codes

The request replaces each model-visible occurrence of an RPG Maker code
with a numbered marker such as `§1§` or `§2§`. The model must return each
number exactly once. Managed profiles can retain selected codes at the
original line edges. See [managed prompt profiles](model-catalogue.md#prompt-profiles).
It can reorder arguments such as `%N`, `\N[n]`, `\V[n]`, `\I[n]`, `\P[n]`,
and `\G` to fit the translated sentence. Every other marker keeps its relative
order. Color and font-size codes stay paired around the corresponding text.
Choice conditions `if(…)` and `en(…)` stay at the beginning.

The restorer rejects missing, repeated, unknown and malformed markers.
Repeated source codes have separate numbers. A literal section sign in game
text is protected too. The single-string retry can show the original codes.
For raw replies and decoded cache entries, the tool verifies code counts and
the order of state changes, including `\FS[n]`, `\PX[n]`, `\PY[n]`, `\>`
and `\<`. MV and MZ handle these escape codes in
`Window_Base.processEscapeCharacter` and `Window_Message.processEscapeCharacter`.
An unusually large field with control-code syntax is refused with a reason.

When a restored letter-only escape runs into an ASCII letter, RPGT adds one
space to preserve the code boundary. This also applies to closing alignment
tags that RS_MessageAlign expands into a letter-only escape. In Show Text,
verified fixed-prefix parsers such as YEP_MessageCore's `\FB`, `\FI` and
`\FR` already recognize that boundary, so the translation keeps its exact
spacing. The editor shows the number of spaces added in the line's provenance.

## Structural garbage

Answers that introduce unmatched closing square brackets, unmatched braces,
code fragments such as `} else` or a trailing `#1`, zero-width characters
(U+200B–U+200D, U+2060 and U+FEFF), or U+FFFD enter the normal retry ladder.
Activity labels these rejections “structural garbage.” The check accounts
for punctuation already in the source, balanced brackets, common emoticons
and protected control codes. Translate requeues affected automatic cache
entries. Human-reviewed entries keep their review protection.

## Plugin argument and script writes

MV's `Game_Interpreter.command356` splits the command on ASCII spaces before
dispatch. A translated positional word must retain the same slot and token
count. The injector refuses a replacement containing an ASCII space or line
break. MZ's `command357` passes a named argument object, so a declared text
argument can contain spaces and line breaks. For encoded plugin arrays,
structures and notes, the injector walks the declared field path and encodes
the replacement back into the same layers of JSON.

A Script command's joined 355 and 655 lines form one JavaScript document for
rewrite checks. Plugin files use the same checks when source translation is
enabled. [Script text](script-text.md)

## Exact echoes

An unchanged model reply can be kept when the text already reads as the
target language, or when removing explicitly kept names, glossary terms and
control codes leaves only non-letter characters. A standalone sound of up to
six letters can also be kept when it repeats a short syllable or ends in
repeated letters. Length alone cannot qualify a word or command.

An exact echo of translatable source gets a focused recheck. If it is still
unchanged, the editor shows it as failed and Translate can request it again.
Existing automatic keeps follow the same rule. A manual or reviewed keep
takes precedence.

## Language and incomplete answers

RPGT hides engine codes before checking language. Lingua compares the visible
text against the supported language models. The checker looks at a whole line
and, when it contains several sentences, at its sentence-sized segments.
Quoted text is checked as a separate span when the rest of the answer shows
target-language evidence. This includes corner brackets such as `『…』`.
Glossary and character-sheet entries that explicitly keep a name in its
source form exclude matching occurrences from language evidence. The name
must occur in the source line and retain its spelling at a word or script
boundary in the answer. Other quoted text still contributes evidence.
The checker also looks for source-only writing and runs of source-language prose inside a
line written in another primary script. A source-language sentence rejected
for English to Spanish would also be rejected for English to Japanese.

- **Complete.** The target language or its writing system is evident and the
  checker finds no source residue.
- **Partial.** Source and target evidence appear together. The translation run
  can retain a partial with `meta.partial` set and will retry it on a later
  run. The injector can apply structurally safe partial text.
- **Untranslated.** The evidence points to the source language or the wrong
  Chinese writing variant. The run reports a failure if its retry produces
  no usable answer or deliberate keep.
- **Unknown.** There is too little language evidence for a verdict. An answer
  can pass the other checks in this state. This covers isolated words and
  names in shared scripts, most very short strings, numbers and punctuation,
  and Han text with no evidence for either writing variant.

Lingua must find a relative confidence gap of at least 0.15 for a language
verdict. The checker requires four letters and, for languages usually written
with spaces, at least two words. Title-cased words provide weak language
evidence because translated lines often retain proper names. Han-only text in
a pair that shares Han is ambiguous unless it contains variant-specific
characters. The OpenCC character dictionaries supply variant evidence.
Characters with a valid form in both variants, such as `台`, do not count
against either variant.

A letter-bearing exact echo gets one focused retry. A second identical answer
is recorded as a deliberate keep so later runs can reuse it. Existing safe
non-echo answers are still reused. Entries marked `partial` are retried unless
they are reviewed. Reviewed entries are never sent for translation or replaced
by a model answer. Model confidence metadata cannot override a partial verdict.
Completeness only guides translation and retries. Injection applies structural
checks to preserve compatibility with earlier caches.

Traditional and Simplified Chinese keep distinct canonical keys. Opening a
pair merges any historical keys for newly recognized spellings, gives current
entries priority, and retires the old files as backups. Auto-detected source
languages are saved per game in the app state directory. A pinned or configured
source takes precedence. An offline inject requires either a known source or
an explicit `--lang`.

The tool also refuses blank replies and model commentary. The commentary
check looks for response headings, enclosing code fences, or several
translation-related cues in an unusually expanded answer. Ordinary dialogue
such as “Please enter the vault” or “Would you like me to bring a torch?”
passes the commentary check.

An answer that echoes a request item as JSON, an adjacent-text wrapper, or a
distinctive clause of the shipped translation instructions is retried. This
covers embedded envelopes, numbered-recovery instructions and Heavy rows with
speaker and editability metadata. Older cache entries with these shapes are
ineligible for injection. Translate re-asks them under the normal review
rules. A batch reply with prolonged character repetition gets one focused
retry before the run reports a persistent loop.

The batch prompt treats game text as material to translate. When an answer
copies another item's source or answer and the two sources differ, the
affected row is re-asked alone without adjacent context. This includes short
whole values and distinctive fragments. Legacy caches have no batch history.
A cached answer that exactly matches a different source in the current game
is rechecked unless the answer passed the batch check or a reviewer approved it.

The detector is Lingua, limited to the supported languages. Whatlang was compared
and misread short French and Portuguese lines.
