# Unity plugin protocol, version 1

The contract between `RPGTTranslate.dll` (in the game) and the app. Plugin source and build: `unity/RPGTTranslate/`. The app's side: `crates/unity/`.

## Mono loader startup

Before Play, RPGT checks readable `mscorlib.dll` metadata for
`System.Reflection.Module.GetPEKind`, which the Mono preloader calls.
If RPGT cannot read that metadata, it tries the normal loader.
For a verified stripped release, RPGT caches an 11.4 MB byte range from
the [Unity 2022.3.62f2 Windows Editor installer](https://unity.com/releases/editor/whats-new/2022.3.62f2)
(`download.unity3d.com`) in the app's `unity/` directory (see
[the security policy](../SECURITY.md#what-rpgt-touches) for the full list of
network hosts). The [BepInEx UnityMono archive](https://unity.bepinex.dev/)
for 2022.3.62 was built for Linux and breaks this Windows player under Proton.
The Windows range starts at byte 290,504,853 and covers selected
`MonoBleedingEdge/lib/mono/unityjit-win32` entries. RPGT checks its length
and SHA-256 and decodes only the 15 pinned core DLLs at their known offsets,
with a fixed LZMA dictionary and output sizes. Doorstop searches
`BepInEx/rpgt-mono` in the working copy before the game's `Managed` folder.
The installer is never run. The Unity engine assemblies and the game's
`Managed` directory stay as shipped. The Mono class libraries are
primarily MIT with some third-party terms. See the
[Unity fork's licence](https://github.com/Unity-Technologies/mono/blob/unity-main/LICENSE).

If the matching archive is unavailable, RPGT explains why and starts without
Doorstop. A fresh preloader error log or fatal startup message disables
Doorstop on later Plays of that game build with the same loader packages.
Choose Rebuild to clear the remembered failure and try translation again.

## Connection
The app listens on a loopback IP address and gives the plugin a URL and a token for this session, in one of two ways:

| Way | Content | Use |
|---|---|---|
| File | `RPGTTranslate.json` beside the DLL: `{"url":"http://127.0.0.1:5000/translate","token":"..."}` | **Preferred.** The plugin reads it again while the app is unreachable, so the app may restart on another port |
| Environment | `RPGT_TRANSLATE_URL`, `RPGT_TRANSLATE_TOKEN` | Wins over the file when the URL is set. Cannot change while the game runs |

- Write the file before the game starts. Replace it atomically (write a new file, then rename). Delete it after the session.
- `url` must be `http://` with a literal loopback address: `127.x.x.x` or `[::1]`. `localhost` is refused. The path is the app's choice.
- `token` must be printable ASCII without spaces.
- The file may have `fit`, the player's text fitting settings: `enabled`, `fitSingleLine`, `fitMultiLine` and `minFontSize`. The plugin reads them once, at start.
- If either is missing or refused at start, the plugin stays off for the session and the game keeps its original text.

## Request
`POST <url>`, `Content-Type: application/json`, `Authorization: Bearer <token>`, one request per connection.

```json
{"v":1,"from":"ja","to":"en","lines":[
  {"id":7,"text":"<b>...</b> ZMCZ","codes":["<b>","</b>","ZMCZ"]}
]}
```

- `lines`: 1 to 32. Lines that appear within about 50 ms of each other travel together.
- `id`: unique for the game session. A repeated request for a line keeps its id.
- `from`, `to`: the language codes in XUnity's config.
- `codes`: parts of `text` the answer must repeat exactly: rich-text tags, and XUnity's number placeholders (`ZMCZ`, `ZMDZ`...). They are listed in order, with repeats.
- The body is plain ASCII, with other characters as `\u` escapes.
- Up to 4 requests may be open at once.

## Reply
Status 200, UTF-8 JSON, at most 4 MiB:

```json
{"v":1,"lines":[{"id":7,"text":"<b>...</b> ZMCZ"}]}
```

Answers are matched by `id`; order does not matter. **To leave a line untranslated for now, leave it out.** Never send the original text to mean "no answer": XUnity would save it as the translation.

The plugin uses an answer only if all of this is true. Otherwise the original stays on screen and the line is asked again:
- `text` is a string that is not blank.
- It has the same `codes`, each the same number of times. They may change order, but no tag may close before it opens.
- The reply has exactly one answer for that `id`.

## Retries
A line is never given up, and XUnity never sees a failure. Waits double from 1 second.

| What happened | Longest wait | Also |
|---|---|---|
| Line left out, or its answer refused | 60 s | Other lines in the reply are used |
| No connection, no reply within 120 s, or any other status | 10 s | The file is read again before the next try |
| Status 400 or 500, or a 200 that is not a valid reply | 10 s | Each line of that batch is sent alone from then on |

What the app should do:
- **Still working after about 30 s:** reply with the lines that are ready, keep working, and answer the rest from memory when asked again.
- **Model loading or paused:** 503. Do not use 500, which ends batching for those lines.
- **Wrong token:** 401.
- **A line the app will not translate:** remember that, and leave it out cheaply each time.
- **A request with an unknown `v`, or one that is not valid JSON:** 400.
- **Redirects** are not followed.

## Other files beside the DLL
- `RPGTTranslate.ttf`: a font for missing characters. Optional, written by the app.
- `RPGTTranslate.unfit.txt`: translations that didn't fit, one JSON string per line. Written by the plugin, read and removed by the app after the game.

## Adding to the protocol
- Both sides ignore fields they do not know. New optional fields do not change `v`.
- Context goes in new fields: `scene` for the whole request; `speaker`, `before` and `after` on a line. These names are reserved. The plugin does not send them yet.
- Raise `v` only for a change that an older side would get wrong. The app must answer with the `v` it was asked in. The plugin refuses any other.

## XUnity config the app must write
`BepInEx/config/AutoTranslatorConfig.ini`. Put the DLL in `BepInEx/plugins/XUnity.AutoTranslator/Translators/` and delete the other DLLs there: they are online translators the player could switch to.

```ini
[Service]
Endpoint=RPGTTranslate
FallbackEndpoint=

[General]
Language=en
FromLanguage=ja

[Behaviour]
UseStaticTranslations=False
HandleRichText=False
HtmlEntityPreprocessing=False
TranslationPostProcessing=None
IgnoreWhitespaceInDialogue=False
MaxCharactersPerTranslation=2500
TemplateAllNumberAway=True
```

These stop XUnity from using its own word list, splitting lines at tags, or changing characters and line breaks.

`TemplateAllNumberAway` gives a line one translation for all its numbers, so a clock asks once. XUnity sends `Lv. 12` as `Lv. ZMCZ` and puts the number back into the answer. A line in its translation files with the same numbers wins, so `1 day` and `2 days` can differ there. It tells at most 32 numbers in a line apart. RPGT leaves lines with more as they are.

- XUnity rewrites this file on its first start, adds about 100 lines and starts it with a byte-order mark. Change only these keys, and keep the rest.
- Remove `RPGT_TRANSLATE_URL` and `RPGT_TRANSLATE_TOKEN` from the game's environment, because they win over the file.

## Limits that remain in XUnity
- It waits 0.9 to 1.8 s for text to settle before asking. The plugin replaces this wait (`Typing.cs`): 0.2 s for text in one piece, and 0.3 to 0.9 s after the last letter of typed text, by the game's own pauses.
- It stops for the session after 8,000 translations, or when text that appears letter by letter reaches it. Lines already in its translation files do not need asking.
- It saves live answers to `_AutoGeneratedTranslations.txt`. RPGT clears this file when it publishes the current snapshot, including before Play. If that snapshot cannot reproduce the generated file, RPGT preserves it under `.rpgmrt-backup/xunity/` outside XUnity's translation directory.

## Tested (2026-12-03)
- **Outside a game:** 147 checks in `unity/RPGTTranslate/tests/`, run by `build.sh`.
- **Games:** one Mono (Unity 6000.0.63) and one IL2CPP (6000.2.7), with a stand-in server. Batches of 14 and 9 lines arrived. After a 6 s reply that answered half, and a 12 s stop with a new port and token, every line was answered about 4 s after the restart.
- **With the app's server (`crates/unity`):** the same two games, 14 and 9 lines. The first answer took 33 s, so it came from memory on a later request. The plugin also passes a pause and a restart on a new port, outside a game.
- **Not seen in a game:** tags, number placeholders, dialogue, long sessions, Windows.
