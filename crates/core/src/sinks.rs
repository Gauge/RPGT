//! What a string literal is *used for* decides whether it may be translated —
//! never the literal itself.
//!
//! A Script command is JavaScript, and JavaScript hands strings to functions.
//! The same Japanese word is content in one call and an identifier in the next:
//!
//! ```javascript
//! $gameMessage.add('テストメッセージAです。') // the player reads this
//! Test.Lookup.getIDsOfType('テストキーA')                             // a lookup key: translate it
//!                                                               // and nothing on screen
//!                                                               // changes, the lookup dies
//! $gameVariables.setValue(938, 'テストトークンA')                          // a token other scripts test
//! $gameScreen.showPicture(1, 'テスト画像A', …)                // an image file name
//! ```
//!
//! Measured over six surveyed games (5,198 literals
//! with source-script letters, each attributed to the function it is an
//! argument of): **61% display, 30% must never be touched, 9% undecidable from
//! context**. Any rule that decides by *shape* — "it has Japanese letters, send
//! it to a model" — puts that 30% in front of a model and breaks the game.
//!
//! Hence a three-way verdict, and the two rules of this module:
//!
//! 1. **Decide by context, never by shape.** The call position is read out of
//!    the source around the literal; anything that cannot be attributed is
//!    [`Verdict::Unknown`], and Unknown is never written.
//! 2. **When rules disagree, the one that refuses wins.** `never_sinks` beats
//!    `display_sinks` beats the stock tables beats Unknown.
//!
//! The stock tables are engine facts, not folklore: every entry was read out of
//! a `rpg_*.js` / `rmmz_*.js` body shipped in this library before it was added,
//! and the file and line are recorded next to it. What the engine *cannot*
//! know is which of a game's own functions its authors used as a text sink —
//! no fixed list can have heard of `TestGameSink.showMessage` (651
//! translatable literals in one game). Those come from configuration
//! (`display_sinks` / `never_sinks`) and from a per-game policy file,
//! `<game>/rpgmrt-text-policy.json`, hand-editable and holding the evidence for
//! its own claims.
//!
//! One call shape gets a table of its own: `this.pluginCommand(name, [ … ])`.
//! The *name* is the dispatch key of whichever plugin receives the call, so
//! element 0 is never a candidate whatever the table says; which of the
//! remaining elements a plugin actually draws is a plugin fact, and the stock
//! [`PLUGIN_COMMANDS`] table records only argument roles read out of a plugin
//! body shipped in this library. Inside a command the table knows, an element
//! it does not list is logic by that same evidence — a status id, a
//! coordinate, an option flag — and is denied, not merely unknown; inside a
//! command it has never heard of, every element stays Unknown and is never
//! written. A game registers its own commands with a `plugin_commands`
//! section (config or policy file), which can widen the set of known commands
//! but never reopen a stock command's proven-logic elements.

use crate::config::Settings;
use crate::config::Value;
use crate::jslex::Doc;

/// What the surrounding program does with a literal.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Verdict {
    /// It is handed to something that puts it on screen.
    Display,
    /// A key, a token, a file name or developer output: never translate.
    Deny,
    /// No context could be attributed to it. Every caller treats it as Deny.
    Unknown,
}

impl Verdict {
    pub fn label(self) -> &'static str {
        match self {
            Verdict::Display => "translate",
            Verdict::Deny => "never",
            Verdict::Unknown => "unknown",
        }
    }
    pub fn is_display(self) -> bool {
        self == Verdict::Display
    }
}

/// Sinks that exist because the shipped engine says so. Each was verified in a
/// body that ships in this library:
///
/// * `$gameMessage.add` — `Game_Message.prototype.add` (`rpg_objects.js:428`
///   MV, `rmmz_objects.js:572` MZ): pushes the text into the message window.
/// * `_logWindow.push` — `Window_BattleLog.prototype.push(methodName)`
///   (`rpg_windows.js:4867` MV, `rmmz_windows.js:5438` MZ) queues
///   `{name: methodName, params}`; `BattleManager._logWindow` is the engine's
///   own battle-log window (`rpg_managers.js:2277` MV, `:2281` MZ). Only the
///   methods in [`PUSH_DISPLAY_METHODS`] display text.
/// * `PIXI.Text` — the first constructor argument is drawn verbatim.
const STOCK_DISPLAY: &[&str] = &[
    "$gamemessage.add",
    "$gamemessage.setspeakername",
    "pixi.text",
];

/// The `push`ed `Window_BattleLog` methods that put a string on screen
/// (`addText` → `this._lines.push(text)`, `rpg_windows.js:4890` MV /
/// `rmmz_windows.js:5461` MZ). The rest are control — `clear`, `wait`,
/// `waitForMove`, `pushBaseLine`, `escape`, `collapse`… — and their argument is
/// a **method name**: translating one makes the battle log call a method that
/// does not exist, silently and mid-battle.
pub const PUSH_DISPLAY_METHODS: &[&str] = &["addText"];

/// Methods whose string argument is a key, a pattern or a file name. Kept
/// deliberately narrow: a wrong `Deny` costs a string, a wrong `Display` costs
/// a working game, and these names are broad English words.
const DENY_METHODS: &[&str] = &[
    "setvalue",    // $gameVariables.setValue(938, 'テストトークンA') — 858 in one game
    "showpicture", // an image file name
    "movpicture",
    "erasepicture",
    "playse", // an audio file name
    "playbgm",
    "playbgs",
    "playme",
    "indexof",
    "lastindexof",
    "includes",
    "startswith",
    "endswith",
    "split",
    "replace",
    "replaceall",
    "match",
    "matchall",
    "search",
    "localecompare",
    "eval",         // source, not text
    "getidsoftype", // a lookup key: 66 measured literals
    "getids",
    "getid",
    "getitembyname",
    "getenemybyname",
    "getactorbyname",
    "addstate", // a state resolved by name is an identifier
    "removestate",
    "isstate",
];

/// callees denied in full, where the method name alone would be too blunt
/// (`log` is a console method *and* a game's own diary text).
const DENY_CALLEES: &[&str] = &[
    "console.log",
    "console.error",
    "console.warn",
    "console.info",
    "console.debug",
    "console.trace",
    "$gamevariables.setvalue",
    "$gameswitches.setvalue",
    "$gameselfswitches.setvalue",
    "$gamescreen.showpicture",
];

// ---------------------------------------------------------------------------
// Plugin commands: the argument roles a shipped plugin body proves
// ---------------------------------------------------------------------------

/// Commands dispatched through `this.pluginCommand(name, [ … ])`, with the
/// elements of the arguments array that the plugin *draws*. The name itself
/// (element 0) is the dispatch key of every plugin command and is never a
/// candidate, listed or not. An element of a listed command that is not
/// listed is logic by the same evidence that lists its siblings, and is
/// denied. Every entry was read out of a plugin body shipping in this
/// library, file and line included:
///
/// * `psm_show_popup` / `psm_ポップアップ表示` — `TestPopupSpriteMessage.js`
///   (FuMI), shipped by two library games. Its dispatcher (`:477`) uppercases
///   what follows `PSM_` and calls `setupPopupMessage(args)` (`:525`), which
///   hands `args[5]` to `Game_Party.setPopupMessage` as the popup text — the
///   string later drawn by `bitmap.drawText(text, …)` (`:917`) — while every
///   other element passes `setArgNum`, indexes
///   `TestPlugin.PSM.popupStatus[Number(args[1])]`, or matches an option flag
///   (`-c`, `-s`) from index 6 (`setupPopupMessageOptions`, `:510`).
/// * `psm_show_popup_b` / `psm_ポップアップ表示b` — same file:
///   `setupPopupMessage_B(args)` (`:551`) takes the text at `args[4]`;
///   `args[5]` is a font face compared against `-1` and `args[7]` a colour
///   split on commas.
const PLUGIN_COMMANDS: &[(&str, &[usize])] = &[
    ("psm_show_popup", &[5]),
    ("psm_ポップアップ表示", &[5]),
    ("psm_show_popup_b", &[4]),
    ("psm_ポップアップ表示b", &[4]),
];

// ---------------------------------------------------------------------------
// Configuration: the learned / hand-written part of the table
// ---------------------------------------------------------------------------

/// Extra sink names from `config.json` and the game's own policy file.
///
/// Names are stored normalized (lowercase, spaces gone) and match a callee
/// exactly or as a dotted suffix, so `TestGameSink.showMessage` and
/// `showMessage` both reach `foo.TestGameSink.showMessage`.
#[derive(Clone, Default, Debug)]
pub struct Sinks {
    learned: Vec<LearnedLiteral>,
    allow: Vec<String>,
    deny: Vec<String>,
    /// Plugin commands from `plugin_commands` (config or policy file):
    /// normalized name → the argument-array elements it draws as text.
    commands: Vec<(String, Vec<usize>)>,
    /// Variable ids from `display_variables` (config or policy file): a
    /// Control-Variables **Script** operand (`command122`, type 4, which the
    /// engine `eval`s) that writes one string literal to one of these ids
    /// stores text the game draws through `\v[id]` — a popup or message the
    /// player has been shown reading. Ids are per-game facts; listing an id
    /// whose value a script also compares still refuses the value, because
    /// the clash rule outranks this table.
    variables: Vec<i64>,
}

/// A `display_variables` section: an array of variable ids. Ids are positive;
/// anything else in the list is ignored.
fn variable_ids(v: Option<&Value>) -> Vec<i64> {
    v.and_then(|x| x.as_array())
        .map(|a| {
            a.iter()
                .filter_map(|e| e.as_i64())
                .filter(|id| *id > 0)
                .collect()
        })
        .unwrap_or_default()
}

/// A `plugin_commands` section from config.json or the policy file:
/// `[{"command": "X_POPUP", "display_args": [5], "note": "evidence …"}]`.
/// Element 0 is the dispatch name of every plugin command and is dropped from
/// any list — no policy translates it. A row missing a command or a usable
/// argument list is dropped rather than trusted halfway.
fn command_rows(v: Option<&Value>) -> Vec<(String, Vec<usize>)> {
    let mut out = Vec::new();
    if let Some(rows) = v.and_then(|x| x.as_array()) {
        for row in rows {
            let Some(name) = row.get("command").and_then(|c| c.as_str()).map(normalize) else {
                continue;
            };
            if name.is_empty() {
                continue;
            }
            let Some(args) = row.get("display_args").and_then(|a| a.as_array()) else {
                continue;
            };
            let mut idxs: Vec<usize> = Vec::new();
            let mut ok = true;
            for a in args {
                match a.as_u64() {
                    Some(n) if n > 0 => idxs.push(n as usize),
                    Some(_) => {} // 0: the dispatch name, never text
                    None => ok = false,
                }
            }
            if ok && !idxs.is_empty() {
                idxs.sort_unstable();
                idxs.dedup();
                out.push((name, idxs));
            }
        }
    }
    out
}

/// Lowercase, no ASCII whitespace: the spelling a callee is compared with.
pub fn normalize(name: &str) -> String {
    name.chars()
        .filter(|c| !c.is_ascii_whitespace())
        .flat_map(|c| c.to_lowercase())
        .collect()
}

pub(crate) fn comment_sink(name: &str) -> String {
    format!("comment-tag:{name}")
}

/// The file a game's own sink policy lives in: this tool only reads it, and the
/// person who played the game (or the observer's evidence) writes it.
pub use crate::game_store::POLICY_FILE;
const POLICY_VERSION: u64 = 1;

#[derive(Clone, Debug, serde::Deserialize, serde::Serialize)]
pub(crate) struct LearnedLiteral {
    pub sink: String,
    pub decision: String,
    pub file: String,
    pub path: String,
    pub location: String,
    pub offset: usize,
    pub script: String,
    pub observations: usize,
}

pub(crate) use crate::game_store::learned_policy_path;

pub(crate) fn read_learned(path: &std::path::Path) -> anyhow::Result<Vec<LearnedLiteral>> {
    let Some(mut root) = crate::config::read_object(path)? else {
        return Ok(Vec::new());
    };
    crate::config::check_version(root.get("policy_version"), POLICY_FILE, POLICY_VERSION)?;
    Ok(serde_json::from_value(
        root.shift_remove("learned_literals")
            .unwrap_or_else(|| Value::Array(Vec::new())),
    )?)
}

fn names(v: Option<&Value>) -> Vec<String> {
    v.and_then(|x| x.as_array())
        .map(|a| {
            a.iter()
                .filter_map(|e| {
                    e.as_str()
                        .map(normalize)
                        .or_else(|| e.get("sink").and_then(|s| s.as_str()).map(normalize))
                })
                .collect()
        })
        .unwrap_or_default()
}

impl Sinks {
    /// `display_sinks` / `never_sinks` from the config, plus the game's policy
    /// file, whose entries are `{"sink": …, "decision": "translate"|"never"}`
    /// (the policy-file shape) or plain string arrays. A
    /// `plugin_commands` section in either file (see [`command_rows`]) adds
    /// plugin commands on top of the stock table.
    pub fn load(cfg: &Settings, game_dir: &std::path::Path) -> anyhow::Result<Sinks> {
        let mut s = Sinks {
            learned: read_learned(&learned_policy_path(game_dir)?)?,
            allow: names(cfg.extra("display_sinks")),
            deny: names(cfg.extra("never_sinks")),
            commands: command_rows(cfg.extra("plugin_commands")),
            variables: variable_ids(cfg.extra("display_variables")),
        };
        let path = game_dir.join(POLICY_FILE);
        let Some(root) = crate::config::read_object(&path)? else {
            return Ok(s);
        };
        crate::config::check_version(
            root.get("policy_version"),
            &path.display().to_string(),
            POLICY_VERSION,
        )?;
        s.allow
            .extend(names(root.get("translate").or(root.get("display_sinks"))));
        s.deny
            .extend(names(root.get("never").or(root.get("never_sinks"))));
        if let Some(rows) = root.get("sinks").and_then(|r| r.as_array()) {
            for row in rows {
                let Some(name) = row.get("sink").and_then(|s| s.as_str()).map(normalize) else {
                    continue;
                };
                match row
                    .get("decision")
                    .and_then(|d| d.as_str())
                    .unwrap_or("")
                    .to_ascii_lowercase()
                    .as_str()
                {
                    "translate" => s.allow.push(name),
                    "never" => s.deny.push(name),
                    _ => {}
                }
            }
        }
        s.commands.extend(command_rows(root.get("plugin_commands")));
        s.variables
            .extend(variable_ids(root.get("display_variables")));
        Ok(s)
    }

    pub(crate) fn learned_verdict(
        &self,
        file: &str,
        path: &[crate::extract::Seg],
        offset: usize,
        script: &str,
        sink: &str,
        verdict: Verdict,
    ) -> Verdict {
        if self.learned.is_empty() || verdict == Verdict::Deny {
            return verdict;
        }
        // A match proves a literal in a particular version of a command.
        // It cannot authorize other arguments or other calls to the same sink.
        let location = crate::cache::location_key(file, path, Some(offset));
        let digest = crate::rpgmaker::text_key(script);
        self.learned
            .iter()
            .find(|row| row.location == location && row.script == digest && row.sink == sink)
            .map_or(verdict, |row| match row.decision.as_str() {
                "translate" if verdict == Verdict::Unknown => Verdict::Display,
                "never" => Verdict::Deny,
                _ => verdict,
            })
    }

    pub(crate) fn displays_comment(
        &self,
        file: &str,
        path: &[crate::extract::Seg],
        source: &str,
        name: &str,
        documented: bool,
    ) -> bool {
        let sink = comment_sink(name);
        if self.denies(&normalize(&sink)) {
            return false;
        }
        let verdict = if documented {
            Verdict::Display
        } else {
            Verdict::Unknown
        };
        self.learned_verdict(file, path, 0, source, &sink, verdict) == Verdict::Display
    }

    fn hits(list: &[String], callee: &str) -> bool {
        list.iter()
            .any(|e| !e.is_empty() && (callee == e || callee.ends_with(&format!(".{e}"))))
    }
    pub(crate) fn has_display_variables(&self) -> bool {
        !self.variables.is_empty()
    }

    pub fn denies(&self, callee: &str) -> bool {
        Self::hits(&self.deny, callee)
    }
    pub fn allows(&self, callee: &str) -> bool {
        Self::hits(&self.allow, callee)
    }
    /// The text elements of a plugin command. The stock table answers first:
    /// its argument denies are facts read out of a shipped plugin body, and a
    /// policy entry for the same command must not reopen them. A policy row
    /// only reaches commands the stock table has never heard of.
    pub fn command(&self, name: &str) -> Option<&[usize]> {
        PLUGIN_COMMANDS
            .iter()
            .find(|(c, _)| *c == name)
            .map(|(_, a)| *a)
            .or_else(|| {
                self.commands
                    .iter()
                    .find(|(c, _)| c == name)
                    .map(|(_, a)| a.as_slice())
            })
    }
    /// True when the game's policy declares this variable's string stores to
    /// be text the player reads (see the `variables` field).
    pub fn shows_variable(&self, id: i64) -> bool {
        self.variables.contains(&id)
    }
    /// A policy assembled in code: only display variables, no other rows.
    pub fn with_variables(ids: impl IntoIterator<Item = i64>) -> Sinks {
        Sinks {
            variables: ids.into_iter().filter(|i| *i > 0).collect(),
            ..Default::default()
        }
    }
}

// ---------------------------------------------------------------------------
// Context: the call a literal was handed to
// ---------------------------------------------------------------------------

/// Where the program stands a literal.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Position {
    /// An argument of a call (possibly one operand of a concatenated chain).
    Argument,
    /// One side of `==` / `===` / `!=` / `<` …: the literal is a value the
    /// program compares, which makes it a key whatever it looks like.
    Comparison,
    /// The right side of an assignment (`label = 'テストラベルA'`).
    Assignment,
    /// Anything else — an array element, a bare statement, an object property.
    Other,
}

impl Position {
    pub fn label(self) -> &'static str {
        match self {
            Position::Argument => "argument",
            Position::Comparison => "comparison",
            Position::Assignment => "assignment",
            Position::Other => "no-call",
        }
    }
}

/// A literal's use: the callee it was handed to (normalized), the byte index of
/// that call's `(`, and the position it sits in.
#[derive(Clone, Debug, PartialEq)]
pub struct Use {
    pub callee: Option<String>,
    pub open: usize,
    pub position: Position,
}

impl Use {
    fn plain(position: Position) -> Use {
        Use {
            callee: None,
            open: usize::MAX,
            position,
        }
    }
}

/// Walk a simple expression run backwards from `to` (exclusive): identifier
/// characters, member dots and complete `[…]` / `(…)` groups, so
/// `items[0].push` is one callee and not three. Returns the index of the first
/// byte before the run that is not part of it.
fn expr_back(b: &[u8], to: usize) -> usize {
    let mut i = to;
    while i > 0 {
        let c = b[i - 1] as char;
        if c.is_ascii_alphanumeric() || c == '_' || c == '.' || c == '$' {
            i -= 1;
            continue;
        }
        if c == ']' || c == ')' {
            let opener = if c == ']' { '[' } else { '(' };
            let mut depth = 0usize;
            let mut k = i;
            while k > 0 {
                k -= 1;
                if b[k] == c as u8 {
                    depth += 1;
                } else if b[k] == opener as u8 {
                    depth -= 1;
                    if depth == 0 {
                        break;
                    }
                }
            }
            if depth != 0 {
                break;
            }
            i = k;
            continue;
        }
        break;
    }
    i
}

/// The byte that gives the position away. Walking back from `from` (the byte
/// before a literal's opening quote), a `+` means the literal is one operand of
/// a concatenation — `'テスト' + name + 'が来ました…！'` is one argument,
/// not three uses — so the operand to its left is consumed and the walk goes on.
/// Anything else is the answer: `(`, `,`, `=`, `<`, an identifier's end…
fn operand_head(b: &[u8], doc: &Doc, from: usize) -> Option<usize> {
    let mut j = from;
    loop {
        while j > 0 && (b[j - 1] as char).is_ascii_whitespace() {
            j -= 1;
        }
        if j == 0 {
            return None;
        }
        if b[j - 1] != b'+' {
            return Some(j - 1);
        }
        j -= 1;
        while j > 0 && (b[j - 1] as char).is_ascii_whitespace() {
            j -= 1;
        }
        if let Some(l) = doc.lits.iter().rev().find(|l| l.end + 1 == j) {
            j = l.start.saturating_sub(1);
        } else {
            j = expr_back(b, j);
        }
    }
}

/// The `(` whose argument list contains byte `from`, or None at a statement
/// boundary — a call never reaches across a `;` or a block.
fn find_open(b: &[u8], from: usize) -> Option<usize> {
    let mut i = from;
    let mut depth = 0usize;
    while i > 0 {
        i -= 1;
        match b[i] {
            b')' => depth += 1,
            b'(' => {
                if depth == 0 {
                    return Some(i);
                }
                depth -= 1;
            }
            b';' | b'{' | b'}' if depth == 0 => return None,
            _ => {}
        }
    }
    None
}

/// The callee expression in front of `open`, normalized: `\`$gameMessage.add\`` →
/// `$gamemessage.add`, `new PIXI.Text(` → `pixi.text` (a `new` keyword is not
/// part of the callee; the object and method are what a policy names).
fn callee_before(src: &str, open: usize) -> Option<String> {
    let stop = expr_back(src.as_bytes(), open);
    let text = src[stop..open].trim().trim_start_matches('.').to_string();
    (!text.is_empty()).then(|| normalize(&text))
}

fn comparison_after(src: &str) -> bool {
    let t = src.trim_start();
    t.starts_with("==") || t.starts_with("!=") || t.starts_with('<') || t.starts_with('>')
}

/// Where the program stands the literal at index `idx` of `doc`.
pub fn use_of(src: &str, doc: &Doc, idx: usize) -> Use {
    let b = src.as_bytes();
    let Some(lit) = doc.lits.get(idx) else {
        return Use::plain(Position::Other);
    };
    if comparison_after(&src[(lit.end + 1).min(src.len())..]) {
        return Use::plain(Position::Comparison);
    }
    // The walk starts *before* the literal's opening quote: the byte that
    // gives the position away is the one in front of the quotes, not the
    // opening quote itself.
    let Some(head) = operand_head(b, doc, lit.start.saturating_sub(1)) else {
        return Use::plain(Position::Other);
    };
    let c = b[head];
    let before = if head > 0 { b[head - 1] } else { 0 };
    match c {
        // `'x' === name` and `name === 'x'` have no callee: the position is all
        // the evidence there is, and it says this literal is a value compared.
        b'=' if matches!(before, b'=' | b'!' | b'<' | b'>') => Use::plain(Position::Comparison),
        b'=' => Use::plain(Position::Assignment),
        b'!' | b'<' | b'>' => Use::plain(Position::Comparison),
        b'(' | b',' => match find_open(b, head + 1) {
            Some(open) => Use {
                callee: callee_before(src, open),
                open,
                position: Position::Argument,
            },
            None => Use::plain(Position::Other),
        },
        _ => Use::plain(Position::Other),
    }
}

fn is_quote(c: u8) -> bool {
    matches!(c, b'"' | b'\'' | b'`')
}

/// Is the literal `idx` inside a plugin-command call — and if so, under which
/// command name and which element of the arguments array? The call must carry
/// the *static* shape `…pluginCommand("NAME", [ … ])`: a plain string-literal
/// name and an array literal of arguments. Anything looser — the name in a
/// variable, arguments assembled at run time, a comment or regex inside the
/// list (whose commas and brackets no byte scanner may count), a template
/// name — is not attributable: None leaves the literal at the plain
/// `pluginCommand` sink, unknown, and unknown is never written.
///
/// Element counting splits on commas at the array's own bracket depth and
/// hops over every string using the spans the lexer reported, so punctuation
/// inside text (`"a], b"`) never moves the cursor.
fn plugin_command_arg(src: &str, doc: &Doc, idx: usize, open: usize) -> Option<PluginCommandArg> {
    let b = src.as_bytes();
    let target = doc.lits.get(idx)?;
    // Quote-inclusive span of every literal, source order — what the walk
    // leaps over instead of reading.
    let spans: Vec<(usize, usize)> = doc
        .lits
        .iter()
        .filter_map(|l| Some((l.start.checked_sub(1)?, l.end + 1)))
        .collect();
    let mut k = 0usize; // spans cursor
    let mut i = open + 1;

    // Argument 0: the dispatch name, a plain string literal, or this is not
    // a call the table may speak about.
    while i < b.len() && b[i].is_ascii_whitespace() {
        i += 1;
    }
    if i < b.len() && b[i] == b'/' {
        return None; // a comment where the name should be
    }
    while k < spans.len() && spans[k].0 < i {
        k += 1;
    }
    if k >= spans.len() || spans[k].0 != i || !is_quote(b[i]) {
        return None;
    }
    let name_lit = doc.lits.iter().find(|l| l.start == i + 1)?;
    if name_lit.substitution {
        return None; // a name with a `${ … }` hole dispatches dynamically
    }
    let name = normalize(&name_lit.value);
    if name.is_empty() {
        return None;
    }
    if target.start == name_lit.start {
        return Some(PluginCommandArg::At(name, 0)); // the question is about the name itself
    }
    i = spans[k].1; // the name's closing quote

    // A comma, then the arguments array — or the shape is not ours.
    while i < b.len() && b[i].is_ascii_whitespace() {
        i += 1;
    }
    if i >= b.len() || b[i] != b',' {
        return None; // single argument, or not a call we can attribute
    }
    i += 1;
    while i < b.len() && b[i].is_ascii_whitespace() {
        i += 1;
    }
    if i >= b.len() || b[i] != b'[' {
        return None; // arguments not a literal array
    }

    // Walk the array. A comma at the array's own depth ends one element and
    // starts the next; the walk lands on the target literal's opening quote
    // because it never reads inside another string.
    let mut elem = 0usize;
    let mut depth = 0usize;
    i += 1;
    loop {
        while i < b.len() && b[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= b.len() {
            return None;
        }
        while k < spans.len() && spans[k].0 < i {
            k += 1;
        }
        if k < spans.len() && spans[k].0 == i {
            if doc.lits[idx].start == i + 1 {
                return Some(PluginCommandArg::At(name, elem));
            }
            i = spans[k].1;
            k += 1;
            continue;
        }
        match b[i] {
            b'.' if depth == 0 && b[i..].starts_with(b"...") => {
                return Some(PluginCommandArg::AfterSpread);
            }
            b'[' | b'(' | b'{' => depth += 1,
            b',' => {
                if depth == 0 {
                    elem += 1;
                }
            }
            b']' if depth == 0 => return None, // the array ended before the target
            b']' | b')' | b'}' => depth -= 1,
            // A comment or regex hides punctuation; a quote the lexer did not
            // report hides anything. Both mean: do not guess an element index.
            b'/' | b'"' | b'\'' | b'`' => return None,
            _ => {}
        }
        i += 1;
    }
}

enum PluginCommandArg {
    At(String, usize),
    AfterSpread,
}

// ---------------------------------------------------------------------------
// The verdict
// ---------------------------------------------------------------------------

fn method_of(callee: &str) -> Option<&str> {
    callee.rsplit('.').next().filter(|m| !m.is_empty())
}

fn ends_dotted(callee: &str, name: &str) -> bool {
    callee == name || callee.ends_with(&format!(".{name}"))
}

/// Count top-level separators, ignoring quoted text, comments and nested
/// expressions. The callee's name alone does not prove the role of siblings.
fn argument_index(src: &str, doc: &Doc, open: usize, end: usize) -> usize {
    let mut depth = 0usize;
    let mut index = 0;
    for (offset, byte) in src.as_bytes()[open + 1..end].iter().enumerate() {
        if !doc.is_code_at(open + 1 + offset) {
            continue;
        }
        match byte {
            b'(' | b'[' | b'{' => depth += 1,
            b')' | b']' | b'}' => depth = depth.saturating_sub(1),
            b',' if depth == 0 => index += 1,
            _ => {}
        }
    }
    index
}

/// A stock sink whose meaning depends on another argument:
/// `Window_BattleLog#push(methodName, …)` takes a **method name** first.
fn battle_log_push(src: &str, doc: &Doc, u: &Use, idx: usize) -> Option<Verdict> {
    let callee = u.callee.as_deref()?;
    if !(callee.ends_with("_logwindow.push") || callee.ends_with("battlelog.push")) {
        return None;
    }
    let lit = doc.lits.get(idx)?;
    let first_index = doc.lits.partition_point(|l| l.start <= u.open);
    let first = doc.lits.get(first_index)?;
    let first_is_method = src[u.open + 1..first.start - 1].trim().is_empty()
        && src[first.end + 1..].trim_start().starts_with(',')
        && first.quote != '`'
        && PUSH_DISPLAY_METHODS.contains(&first.value.as_str());
    Some(
        if first_is_method && argument_index(src, doc, u.open, lit.start - 1) == 1 {
            Verdict::Display
        } else {
            Verdict::Deny
        },
    )
}

/// Loader arguments are machine values even if the resource is absent and
/// therefore cannot be found in the game's asset index.
pub(crate) fn asset_callee(callee: &str) -> bool {
    let Some((object, method)) = callee.rsplit_once('.') else {
        return false;
    };
    let object = object.rsplit('.').next().unwrap_or(object);
    match object {
        "imagemanager" => {
            method.starts_with("load")
                || method.starts_with("reserve")
                || method.starts_with("request")
        }
        "bitmap" | "fontmanager" | "effekseermanager" => method == "load",
        "audiomanager" => method == "createbuffer",
        _ => false,
    }
}

fn denies_stock(callee: &str) -> bool {
    if asset_callee(callee) || DENY_CALLEES.iter().any(|d| ends_dotted(callee, d)) {
        return true;
    }
    method_of(callee)
        .map(|m| DENY_METHODS.contains(&m))
        .unwrap_or(false)
}

/// A denied script literal only silences a matching data value when the script
/// uses the literal as data identity. Asset and diagnostic sinks do not compare
/// the names of game content.
pub(crate) fn protects_data_key(src: &str, doc: &Doc, idx: usize, sinks: &Sinks) -> bool {
    let usage = use_of(src, doc, idx);
    if usage.position == Position::Comparison {
        return true;
    }
    if let Some(callee) = &usage.callee {
        let method = method_of(callee).unwrap_or_default();
        if callee.starts_with("console.")
            || matches!(
                method,
                "showpicture"
                    | "movpicture"
                    | "erasepicture"
                    | "playse"
                    | "playbgm"
                    | "playbgs"
                    | "playme"
            )
            || asset_callee(callee)
        {
            return false;
        }
        return method == "getitemifnotfull"
            || sinks.denies(callee)
            || classify(src, doc, idx, sinks).0 == Verdict::Deny;
    }
    // The item spawn-table shape uses [name, quantity] pairs.
    let prefix = src[..doc.lits[idx].start.saturating_sub(1)].trim_end();
    let brackets = prefix.trim_end_matches(|ch: char| ch.is_whitespace() || ch == '[');
    prefix.ends_with('[') && brackets.trim_end().ends_with("items:")
}

fn allows_stock(callee: &str) -> bool {
    if STOCK_DISPLAY.iter().any(|s| ends_dotted(callee, s)) {
        return true;
    }
    // `addText` is the display method itself; only a battle-log window has one.
    method_of(callee) == Some("addtext")
        && (callee.contains("_logwindow") || callee.contains("battlelog"))
}

/// Decide one literal. Returns the verdict and the sink to report it under, so
/// a game's policy file can be written from the report this produced.
///
/// The order encodes the two rules of this module: every refusing rule runs
/// before every allowing one, so a policy entry can widen what is refused but
/// can never write over a stock deny.
pub fn classify(src: &str, doc: &Doc, idx: usize, sinks: &Sinks) -> (Verdict, String) {
    let Some(lit) = doc.lits.get(idx) else {
        return (Verdict::Unknown, Position::Other.label().to_string());
    };
    // A `${ … }` hole is filled by an expression; the parts around it are not a
    // sentence, and rewriting one can change the code between the braces.
    if lit.substitution {
        return (Verdict::Unknown, "template".into());
    }
    let u = use_of(src, doc, idx);
    let callee = u.callee.clone().unwrap_or_default();

    if !callee.is_empty() && sinks.denies(&callee) {
        return (Verdict::Deny, callee);
    }
    if u.position == Position::Comparison {
        return (Verdict::Deny, Position::Comparison.label().to_string());
    }
    if !callee.is_empty() && denies_stock(&callee) {
        return (Verdict::Deny, callee);
    }
    if let Some(verdict) = battle_log_push(src, doc, &u, idx) {
        return (verdict, callee);
    }
    // Plugin commands: `pluginCommand(name, [ … ])`, judged by
    // (command, element) against the table this module can vouch for — and
    // before the generic allow-list, so allowing the callee cannot reopen an
    // element the plugin's own body proves is logic.
    if method_of(&callee) == Some("plugincommand") && u.position == Position::Argument {
        match plugin_command_arg(src, doc, idx, u.open) {
            Some(PluginCommandArg::AfterSpread) => return (Verdict::Deny, callee),
            Some(PluginCommandArg::At(name, elem)) => {
                let sink = format!("this.plugincommand {name} arg[{elem}]");
                if elem == 0 {
                    return (Verdict::Deny, sink); // the dispatch name, every command
                }
                return match sinks.command(&name) {
                    Some(args) if args.contains(&elem) => (Verdict::Display, sink),
                    Some(_) => (Verdict::Deny, sink),
                    None => (Verdict::Unknown, sink),
                };
            }
            None => (),
        }
    }
    if !callee.is_empty() && allows_stock(&callee) {
        let verdict = if argument_index(src, doc, u.open, lit.start - 1) == 0 {
            Verdict::Display
        } else {
            Verdict::Deny
        };
        return (verdict, callee);
    }
    if !callee.is_empty() && sinks.allows(&callee) {
        return (Verdict::Display, callee);
    }
    if callee.is_empty() {
        return (Verdict::Unknown, u.position.label().to_string());
    }
    (Verdict::Unknown, callee)
}

/// Trace plain local bindings in one eval body. All uses must be copies,
/// concatenations, or arguments in display positions. Unknown uses veto the
/// binding as well as the bindings that feed it.
pub(crate) fn local_display(source: &str, doc: &Doc, sinks: &Sinks) -> Vec<(Verdict, String)> {
    local_display_with(source, doc, sinks, |_, _| None)
}

pub(crate) fn local_display_with(
    source: &str,
    doc: &Doc,
    sinks: &Sinks,
    additional_sink: impl Fn(usize, usize) -> Option<bool>,
) -> Vec<(Verdict, String)> {
    use std::collections::{BTreeMap, BTreeSet};

    let mut results = vec![(Verdict::Unknown, "assignment".to_owned()); doc.lits.len()];
    if doc.broken || source.contains("\\u") || doc.lits.iter().any(|lit| lit.substitution) {
        return results;
    }
    let tokens = doc.tokens(source);
    let word = |i: usize| tokens.get(i).map_or("", |token| token.text);
    if tokens
        .iter()
        .any(|token| matches!(token.text, "eval" | "with" | "Function"))
    {
        return results;
    }
    let newline = |i: usize| {
        i > 0 && i < tokens.len() && source[tokens[i - 1].end..tokens[i].start].contains('\n')
    };
    // An expression in this pass is a sequence of single operands separated
    // by +. Even a function result or property access is outside this grammar.
    let operands = |from: usize, to: usize| {
        from < to
            && (to - from) % 2 == 1
            && (from..to).all(|i| {
                if (i - from) % 2 == 1 {
                    word(i) == "+"
                } else {
                    tokens[i].literal.is_some()
                        || crate::jslex::ascii_identifier(word(i))
                        || word(i).bytes().all(|c| c.is_ascii_digit())
                }
            })
    };
    let mut block = None;
    let mut enclosing = vec![None; tokens.len()];
    for i in 0..tokens.len() {
        enclosing[i] = block;
        match word(i) {
            "{" => block = Some(i),
            "}" => block = block.and_then(|parent| enclosing[parent]),
            _ => {}
        }
    }
    let mut bindings = BTreeMap::new();
    for i in 1..tokens.len() {
        if crate::jslex::ascii_identifier(word(i)) && matches!(word(i - 1), "var" | "let" | "const")
        {
            bindings.entry(word(i)).or_insert_with(Vec::new).push(i);
        }
    }
    if bindings.is_empty() {
        return results;
    }
    let mut used = BTreeSet::new();
    let mut literals = BTreeMap::<_, Vec<_>>::new();
    let mut edges = BTreeMap::<_, BTreeSet<_>>::new();
    let mut sinks_found = BTreeMap::new();

    for i in 0..tokens.len() {
        let name = word(i);
        let Some(declarations) = bindings.get(name) else {
            continue;
        };
        let declared = declarations.contains(&i);
        let start_of_assignment = i == 0
            || matches!(word(i - 1), ";" | "{" | "}" | ")" | "else")
            || (newline(i) && !matches!(word(i - 1), "." | "?." | "[" | "(" | "," | "+" | "="));
        if matches!(word(i + 1), "=" | "+=") && (declared || start_of_assignment) {
            let from = i + 2;
            let mut to = from;
            while to < tokens.len()
                && !matches!(word(to), ";" | "}" | "else")
                && !(to > from
                    && newline(to)
                    && crate::jslex::ascii_identifier(word(to))
                    && word(to - 1) != "+")
            {
                to += 1;
            }
            if operands(from, to) {
                used.insert(i);
                for j in (from..to).step_by(2) {
                    if let Some(idx) = tokens[j].literal {
                        literals.entry(name).or_default().push(idx);
                    } else if bindings.contains_key(word(j)) {
                        used.insert(j);
                        edges.entry(word(j)).or_default().insert(name);
                    }
                }
            }
        } else if declared && (matches!(word(i + 1), ";" | "}") || newline(i + 1)) {
            used.insert(i);
        }
    }

    let mut bad = BTreeSet::new();
    for i in 0..tokens.len() {
        let name = word(i);
        let Some(declarations) = bindings.get(name) else {
            continue;
        };
        let declaration_scope = enclosing[declarations[0]];
        let inside_scope = std::iter::successors(enclosing[i], |&parent| enclosing[parent])
            .any(|parent| Some(parent) == declaration_scope);
        if declarations.len() != 1 || (declaration_scope.is_some() && !inside_scope) {
            bad.insert(name);
        }
        if used.contains(&i) {
            continue;
        }
        let mut left = i;
        let mut right = i + 1;
        while left >= 2 && word(left - 1) == "+" {
            left -= 2;
        }
        while word(right) == "+" && right + 1 < tokens.len() {
            right += 2;
        }
        if left == 0
            || !operands(left, right)
            || !matches!(word(left - 1), "(" | "," | "[")
            || !matches!(word(right), ")" | "," | "]")
        {
            bad.insert(name);
            continue;
        }
        let mut depth = 0usize;
        let Some(open) = (0..left).rev().find(|&j| match word(j) {
            ")" | "]" | "}" => {
                depth += 1;
                false
            }
            "(" | "[" | "{" if depth == 0 => true,
            "(" | "[" | "{" => {
                depth -= 1;
                false
            }
            _ => false,
        }) else {
            bad.insert(name);
            continue;
        };
        if word(open) == "[" && open > 0 && word(open - 1) == "(" {
            let callee = callee_before(source, tokens[open - 1].start).unwrap_or_default();
            if callee == "$gamemessage.setchoices" && !sinks.denies(&callee) {
                sinks_found.insert(name, callee);
                continue;
            }
        }
        if word(open) != "(" {
            bad.insert(name);
            continue;
        }
        let at = tokens[open].start;
        let callee = callee_before(source, at).unwrap_or_default();
        let arg = argument_index(source, doc, at, tokens[left].start);
        let name_is_safe = !sinks.denies(&callee) && !denies_stock(&callee);
        let display = if callee.ends_with("_logwindow.push") || callee.ends_with("battlelog.push") {
            arg == 1
                && tokens
                    .get(open + 1)
                    .and_then(|t| t.literal)
                    .is_some_and(|lit| {
                        word(open + 2) == ","
                            && PUSH_DISPLAY_METHODS.contains(&doc.lits[lit].value.as_str())
                    })
        } else {
            (allows_stock(&callee) && arg == 0)
                || (method_of(&callee) != Some("plugincommand") && sinks.allows(&callee))
        };
        let display = additional_sink(at, arg).unwrap_or(name_is_safe && display);
        if display && !sinks.denies(&callee) {
            sinks_found.insert(name, callee);
        } else {
            bad.insert(name);
        }
    }

    loop {
        let mut changed = false;
        for (&from, destinations) in &edges {
            for to in destinations {
                if bad.contains(to) {
                    changed |= bad.insert(from);
                }
                if let Some(sink) = sinks_found.get(to).cloned() {
                    if let std::collections::btree_map::Entry::Vacant(entry) =
                        sinks_found.entry(from)
                    {
                        entry.insert(sink);
                        changed = true;
                    }
                }
            }
        }
        if !changed {
            break;
        }
    }
    // A copy that never reaches a display is an unproven escape as well.
    loop {
        let count = bad.len();
        for (&from, destinations) in &edges {
            if destinations
                .iter()
                .any(|to| bad.contains(to) || !sinks_found.contains_key(to))
            {
                bad.insert(from);
            }
        }
        if bad.len() == count {
            break;
        }
    }
    for (name, indices) in literals {
        for idx in indices {
            if bad.contains(name) {
                results[idx] = (Verdict::Deny, "local flow".to_owned());
            } else if let Some(sink) = sinks_found.get(name) {
                results[idx] = (Verdict::Display, sink.clone());
            }
        }
    }
    results
}

#[cfg(test)]
mod tests;
