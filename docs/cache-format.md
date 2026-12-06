# Translation cache

## Shared entries and game overrides

`cache/<source>_<target>.json` is a JSON object. The language names in
the filename use the application's canonical language keys. Translation keys
are the lowercase SHA-256 hex of the exact UTF-8 source string. A v2 file also
contains the reserved property `"$version": 2`.

Each translated entry has a `t` string and a `meta` object with these fields:

| Field | Value |
|---|---|
| `pass` | `fast`, `improved`, legacy `quality`, `manual` or `imported` |
| `model` | Model identifier, or `null` if unknown |
| `judge` | Optional model ID used for the final check of an Improved entry |
| `time` | RFC 3339 timestamp, or `null` if unknown |
| `reviewed` | Whether a human signed off on the answer |
| `partial` | Optional flag for a structurally safe but incomplete answer |
| `kept` | Optional flag for a confirmed keep-original answer |
| `escape_spaces` | Optional count of spaces inserted at restored control-code boundaries |

Reviewed and manual entries have the highest rank. Improved and legacy Quality
entries share the next rank, followed by plain translations and unreviewed
Imported entries. Manual answers can be unreviewed. A translation pass can refresh an answer at the
same rank and applies this precedence again against the latest disk contents
under the pair lock. Before a run replaces or removes a v2 entry, it saves
the old value in a timestamped `.before-update-…` backup beside the pair.
Each run writes one backup, created on its first displacement and updated
atomically on later flushes. It keeps the earliest displaced value for each
key. Each pair keeps the 20 most recently written displaced-entry backups.
Migration, import and clear-pair backups are outside this retention policy.

**Translate everything again** skips reviewed answers. A repeated source can
still be requested if some occurrences lack a reviewed answer. A shared
update leaves the reviewed location override intact.

Overrides are stored in `cache/overrides/<pair>/<game>.json`. The game key is
the SHA-256 of the canonical original directory path, encoded on this machine.
Each file is a JSON object with `version: 1` and an `entries` map. Keys in that
map hash the compact JSON array `[file, segments, script_offset]` with SHA-256.
The engine supplies the extraction file identifier and typed path segments.
An array index is an integer, an object key is a string, and the Script-command
literal's content start is a byte offset. Other locations use `null` in the
offset slot. Each map value has `source` (the source hash) and `entry` (the
translation with provenance). An override applies when both its location and
source hash match. The injector uses it before the shared answer, except that
a reviewed or manual shared answer outranks an unreviewed Improved or Quality override.
The injector still performs the normal text and Script-command safety checks.
An unreviewed Improved or Quality override that echoes the model request falls back to
the shared draft. Improve saves accepted changes in the location map and backs up the prior file before
replacing existing entries.

Moving or renaming the original game folder changes its path-based key and
leaves the old overrides behind. Move the game's translation file
(beside `Game.exe`) with the folder: RPGT takes it in when it scans the
game at its new location, below any line edited there.

`cache/<pair>.games.txt` records path identities for the library. It also
keeps folder names for older versions. An older name without a path identity
is used only when it identifies one game in the library. A game is
added the moment Translate starts for the pair, before any line is answered,
so a stopped or failed first run still lists it under **Translated**. **Clear
translations** clears only the selected game for the active pair: it backs up
and removes that game's translation file, restores original data files in a full
working copy, retires that game's overrides and Auto fix tally, drops that
game's started marker, and removes that game's lines from the shared pair cache
(after backing up the pair file). Other games keep their translation files and
cache entries. Other pairs and per-game settings remain available.

The **Auto fixed** tile reads `cache/autofixed/<pair>/<game>.json`: a JSON
object with `version: 1` and `fixed`, the lines Auto fix has replaced for that
game and pair. It is a tally, not a translation — nothing injects from it —
and **Clear translations** retires it with the overrides, so the
tile counts from zero again.

## Upgrading v1

Unstamped pairs and pairs stamped v1 can be read without changing their
translation data. The first cache write takes the existing pair lock, creates
an exact timestamped `.v1-backup-…` next to the old pair, and atomically
publishes the v2 map. Plain values and unreviewed v1 metadata become Fast
entries with unknown model and time. Existing reviewed flags are preserved
and manual answers are marked reviewed. Legacy metadata extensions stay
local.

During the upgrade, the sidecar `<pair>.version.json` announces
`{"version":2,"migrating":true}` so a v1 executable that checks the stamp
cannot write. This is followed by the atomic body replacement and the final
`{"version":2}` stamp. After interruption the v2 reader can use either whole
body and complete the upgrade on the next write. Both the body version and
the sidecar version are checked. Unreadable files and versions newer than the
reader supports are preserved and reported.

## Translation packs

`.rpgmrt` packs are no longer supported, and RPGT does not read old `.rpgmrt` files (it never deletes them). To share a translation, copy the [translation file](translation-file.md) next to the other copy's `Game.exe`; RPGT takes it in when it scans that game.

## Per-game resources

`state/pack-<game key>-<pair>.json` keeps each game's resources for one pair. It uses `version: 1` and a `resources` object: a hash-keyed `glossary` of translated terms, a hash-keyed `character_sheet` with target names and optional character notes, and a `policy` with the game's machine-readable sink rules if available. See [Characters and pronouns](characters.md).
A sheet saved by the retired Quality pass may include a local `quality` object. Its `terms` map
resolves sub-string terms by source hash, extraction location key, and UTF-8
byte range. Character notes include an optional `addresses_others` field.
Saving resources preserves the previous file before replacing it.
