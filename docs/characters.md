# Characters and pronouns

RPGT keeps a pronoun for each named character in a game. List the names from
the actor database and dialogue, and set **he**, **she**, **they** or your own
pronouns for the characters that matter, from the terminal. Use the name
printed by `--list`:

```sh
rpgt characters /path/to/original --list
rpgt characters /path/to/original --set "Vela" they
```

Both commands use the current language pair. Use `--lang` and `--target` to
choose a different pair. The list includes the source name, target name,
pronouns, note, and the counts of spoken lines and mentions. The
`pronoun_source` field is `user`, `game`, `model`, or `guess` for known
values and is empty for `unknown`.

With YEP_MessageCore enabled, RPGT translates literal speaker labels in
`\n<…>`, `\n1<…>` through `\n5<…>`, `\nc<…>` and `\nr<…>`. The original
escape and any embedded formatting codes stay byte-for-byte. An actor name
and an identical label share a translation. RPGT uses the character sheet
or glossary when available and offers other labels as individual name terms.
An explicit choice to keep the name in its source script takes precedence.
Translate and Inject apply resolved names to existing cached dialogue.

RPGT attributes a message to an explicit MZ or YEP name box, an actor
reference used as a label, or documented plugin command fields that identify
the speaker. These fields can also be supplied through literal Script
dispatcher calls. ExternMessage can identify the speaker with a literal
`:name[…]` directive even when the plugin hides the tag. A name-box cue
applies to the message it labels. An inline actor label applies to its own
line. A new message, branch boundary or unexamined call ends staged evidence.
When the message has no explicit speaker, RPGT can use a face file and
index that belongs to one actor or appears with one explicit speaker across
the game. It leaves the speaker unknown when that slot has conflicting
owners or messages use it alongside portraits staged by switches or
variables. A staged picture filename can suggest a speaker when it matches
one actor exactly. Filename variants need a matching explicit speaker seen
with that picture. Conflicting evidence disqualifies the filename. An
unlabelled actor reference needs corroboration from an explicit speaker
elsewhere in the game and applies only to its own line.

Translate uses your choice first. An unambiguous pronoun set written in an
actor profile comes next. A general-purpose model can use the profile and
examples of the character speaking and mentions with the other speaker identified where available. RPGT uses a
known inferred answer only at confidence 0.75 or higher. Unknown answers are cached
too. The model pass considers characters who speak in at least three lines
or are mentioned in at least three. It records up to 40 inferred entries per
game and pair. The active general-purpose endpoint can do this work. When
Self Host uses a translation-only model, RPGT first looks for an already
installed general-purpose model, uses the same session to run it, then loads
the translator.

After these sources, RPGT can guess **he** or **she** from the source scan
for characters with at least three spoken lines or three mentions. The
catalogue currently supplies Japanese clues for first-person words, sentence
endings, feminine forms of address, and role words in names or actor profiles.
Forms of address can count when the speaker is unknown. First-person words
and sentence endings require an identified speaker and clues on at least
1% of the character's distinct spoken lines, with half-weight clues counted
accordingly.
At least one clue family must reach a decision, and the families that decide
must agree. Set a character to `unknown` to suppress the guess. RPGT recomputes
guesses from the scan and keeps them out of the resource file.

PLaMo 3 Translate can use one earlier translation exchange to help resolve a
line's subject. RPGT picks the last named character other than the speaker
in the line itself, then looks in the preceding lines available as context,
nearest first. A bare name on its own does not supply an exchange subject.
A name or actor-name code at the start of a message can identify the speaker.
A later label with dialogue on the same row can change the speaker within
the message. RPGT uses the speaker for character evidence and skips them
when selecting an exchange subject. It sends the exchange
when the chosen character uses **he** or **she**, has a translated name, and
the exchange fits the context budget.
Translate and Auto fix can use a name translated earlier in the same run.
Single-line retries use the same exchange.

After changing a pronoun, run **Translate** to recheck the lines where that
character speaks or is mentioned. With PLaMo, this also rechecks lines
that select the character from a preceding line. RPGT publishes
a successful recheck for that line location and preserves the prior translation
if the request fails. Manual and reviewed translations stay protected. Improve
uses the same sheet for its candidate and judge requests, including the
speaker's pronouns and the characters present in the scene excerpt.

The data lives in the `state/pack-<game key>-<pair>.json` resource
file. Older entries can omit the optional `pronouns` object. The object records
the value, authority, optional note, model confidence, and the time of a pronoun
change.
