# Characters and pronouns

Open **Characters** in the advanced editor to see names from the actor
database and dialogue. Set pronouns for the characters that matter. Choose
**he**, **she**, **they** or **custom**, and optionally add a note. Changes save
automatically as you choose or type. From the terminal, use the name printed by
`--list`:

```sh
rpgt characters /path/to/original --list
rpgt characters /path/to/original --set "Vela" they
```

Both commands use the current language pair. Use `--lang` and `--target` to
choose a different pair. The list includes the source name, target name,
pronouns, note, and the counts of spoken lines and mentions.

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
examples of the character speaking and mentions with the other speaker identified where available. RPGT uses an
inferred answer only at confidence 0.75 or higher. Unknown answers are cached
too. The model pass considers characters who speak in at least three lines
or are mentioned in at least three. It records up to 40 inferred entries per
game and pair. The active general-purpose endpoint can do this work. When
Self Host uses a translation-only model, RPGT first looks for an already
installed general-purpose model, uses the same session to run it, then loads
the translator. With a translation-only endpoint or no compatible installed
judge, Translate uses the available user and game data.

After changing a pronoun, run **Translate** to recheck the lines where that
character speaks or is mentioned. RPGT publishes a successful recheck for
that game's line location and preserves the prior translation if the request
fails. Manual and reviewed translations stay protected. Improve uses the same sheet for its candidate and judge requests, including
the speaker's pronouns and the characters present in the scene excerpt.

The data lives in the `state/pack-<game key>-<pair>.json` resource
file. Older entries can omit the optional `pronouns` object. The object records
the value, authority, optional note, model confidence, and the time of a pronoun
change.
