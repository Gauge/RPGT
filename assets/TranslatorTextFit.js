/*:
 * @target MZ
 * @target MV
 * @plugindesc v1.1.10 Fits, wraps and substitutes runtime text (installed by RPGMrt).
 * @author RPG Translator
 * @help
 *
 * Dynamic text auto-fit for translated games. Three engine-independent
 * hooks shrink text to fit its real draw region instead of letting the
 * engine clip it:
 *   - Bitmap.drawText single-line draws that exceed their maxWidth
 *   - Window_Base.drawTextEx blocks (help, choices, name box, battle log)
 *   - the standard message window (width; height with Fit Message Height)
 *
 * Cell widths: MV drawTextEx carries no width, so a layout plugin that
 * draws labels inside narrow bars or columns of one wide window (a
 * full-screen status screen) overflows its cell while still fitting the
 * window. The cell is learned at runtime: the game right-aligns a
 * companion value in the same row, and the box it draws that value into
 * ends exactly where the cell ends, so a widthless draw is capped to the
 * edge the game itself targeted. Cell Widths stays as the manual override
 * for a row that never draws a companion value: "Window_Status:260" pins
 * widthless drawTextEx runs in that window class to 260 px, and
 * "Window_Status:260:40" also reserves 40 px on the right for a value the
 * game right-aligns at the cell edge after the label. A configured class
 * always wins over what was learned, so nothing this tool measured by hand
 * is ever second-guessed at runtime.
 *
 * Do not edit: managed automatically by RPG Translator.
 *
 * @param enabled
 * @text Enabled
 * @desc Enables wrapping and overflow fitting.
 * @type boolean
 * @on Active
 * @off Off
 * @default true
 *
 * @param minFontSize
 * @text Minimum Font Size
 * @desc Smallest font RPGMrt uses when shrinking text.
 * @type number
 * @min 8
 * @max 96
 * @default 8
 *
 * @param fitMessages
 * @text Fit Message Height
 * @desc Also height-fit message pages for fixed-height text boxes (shrinks tall pages). Message width-fit is always active.
 * @type boolean
 * @on Fit width + height
 * @off Width only
 * @default false
 *
 * @param fitSingleLine
 * @text Fit Single-Line Draws
 * @desc Auto-shrink Bitmap.drawText draws that exceed their maxWidth.
 * @type boolean
 * @on true
 * @off false
 * @default true
 *
 * @param fitMultiLine
 * @text Fit Multi-Line Draws
 * @desc Auto-shrink Window_Base.drawTextEx blocks (help, choices, names, battle log).
 * @type boolean
 * @on true
 * @off false
 * @default true
 *
 * @param excludedWindows
 * @text Excluded Window Classes
 * @desc Window class names that are never rescaled, comma-separated (e.g. Window_Gold,Window_DebugLeft).
 * @type string
 * @default
 *
 * @param cellWidths
 * @text Cell Widths
 * @desc Manual override for the runtime learner. Window class and cell width pairs, comma-separated (e.g. Window_Status:260). Caps widthless drawTextEx runs in that window class, for bars/columns narrower than the window. A third part (Window_Status:260:40) reserves room at the cell's right edge for a right-aligned companion value. A class listed here ignores whatever the plugin learned.
 * @type string
 * @default
 */
(function() {
    "use strict";

    var PLUGIN_NAME = "TranslatorTextFit";
    if (window.__translatorTextFitLoaded) { return; }
    window.__translatorTextFitLoaded = true;
    if (typeof Bitmap === "undefined" || typeof Window_Base === "undefined") {
        return;
    }

    /**
     * Bitmap.prototype.drawText, replaced once for every RPGMrt script (the
     * same function in BootGuard, LoadTime, TextFit and the observer). The first
     * RPGMrt script in the plugin list replaces it before the game's plugins
     * load, so a plugin that keeps the function it found at load and compares
     * it later still finds the same one. `use(make)` adds a hook, `make(draw)`
     * returning a function around `draw`: inside the shared replacement while
     * no game plugin has replaced it since (each hook added later runs outside
     * the ones before it), otherwise on top, as a wrapper of its own.
     */
    function rpgmrtDrawTextHooks(Bitmap) {
        if (typeof Bitmap !== "function" || !Bitmap.prototype || typeof Bitmap.prototype.drawText !== "function") { return null; }
        var hub = Bitmap.__rpgmrtDrawText;
        if (hub && hub.version === 1) { return hub; }
        var current = Bitmap.prototype.drawText;
        var dispatch = function () { return current.apply(this, arguments); };
        hub = {
            version: 1,
            dispatch: dispatch,
            use: function (make) {
                var proto = Bitmap.prototype;
                if (proto.drawText === dispatch) { current = make(current); }
                else { proto.drawText = make(proto.drawText); }
            },
        };
        Bitmap.prototype.drawText = dispatch;
        try {
            Object.defineProperty(Bitmap, "__rpgmrtDrawText", { value: hub, configurable: true, writable: true });
        } catch (e) { Bitmap.__rpgmrtDrawText = hub; }
        return hub;
    }

    // Above zero while RPGMrt prepares or draws text for the screen; shared
    // by RPGMrt's plugins. A value the game's own code reads outside it
    // (a PIXI text's `text`) is the one the game gave.
    var displayContext = (function() {
        var context = window.__rpgmrtDisplayContext;
        if (context && typeof context.depth === "number") { return context; }
        context = { depth: 0 };
        try {
            Object.defineProperty(window, "__rpgmrtDisplayContext",
                                  { value: context, configurable: true, writable: true });
        } catch (e) { window.__rpgmrtDisplayContext = context; }
        return context;
    })();

    // ------------------------------------------------------------------
    // Parameters (from the plugins.js entry; defensive: accept native
    // JSON types as well as the editor's strings).
    // ------------------------------------------------------------------
    var raw = {};
    try {
        if (window.PluginManager && typeof PluginManager.parameters === "function") {
            raw = PluginManager.parameters(PLUGIN_NAME) || {};
        }
    } catch (e) { raw = {}; }

    function asBool(v, dflt) {
        if (v === undefined || v === null || v === "") { return dflt; }
        if (typeof v === "boolean") { return v; }
        var s = String(v).toLowerCase();
        return s === "true" || s === "1" || s === "on" || s === "yes";
    }
    function asInt(v, dflt) {
        var n = parseInt(v, 10);
        return isNaN(n) ? dflt : n;
    }
    function asList(v) {
        var out = [];
        if (Object.prototype.toString.call(v) === "[object Array]") {
            for (var i = 0; i < v.length; i++) { out.push(String(v[i])); }
            return out;
        }
        if (typeof v === "string" && v.length) {
            var parts = v.split(",");
            for (var j = 0; j < parts.length; j++) {
                var p = parts[j].replace(/^\s+|\s+$/g, "");
                if (p.length) { out.push(p); }
            }
        }
        return out;
    }

    var CFG = {
        enabled: asBool(raw.enabled, true),
        minFont: Math.min(96, Math.max(8, asInt(raw.minFontSize, 8))),
        fitMessages: asBool(raw.fitMessages, false),
        fitSingle: asBool(raw.fitSingleLine, true),
        fitMulti: asBool(raw.fitMultiLine, true),
        excluded: asList(raw.excludedWindows),
        cellWidths: asList(raw.cellWidths)
    };

    // "Window_Class:260" -> { Window_Class: {w: 260, m: 0} }, and
    // "Window_Class:260:40" -> { ..., m: 40 }. A cell is the layout
    // region a plugin draws inside (a status bar, a column); it is smaller
    // than the window and the engine never learns it, so it arrives here
    // as configuration. The optional margin is the room a companion value
    // (right-aligned at the cell's right edge after the label) needs, so
    // the shrunken label never reaches into it.
    var CELLS = {};
    for (var _ci = 0; _ci < CFG.cellWidths.length; _ci++) {
        // [^:]+ for the class on purpose: a greedy (.*) would let the
        // optional margin group steal the real width (verified in-engine:
        // "Class:260:40" parsed as width 40). Window class names never
        // contain a colon.
        var _cm = /^([^:]+):(\d+)(?::(\d+))?$/.exec(CFG.cellWidths[_ci]);
        if (_cm) {
            CELLS[_cm[1]] = { w: parseInt(_cm[2], 10),
                              m: parseInt(_cm[3], 10) || 0 };
        }
    }

    // ------------------------------------------------------------------
    // Local QA debug bridge, enabled by a marker file.
    // Commercial NW.js builds frequently strip --remote-debugging-port
    // from the command line AND ignore chromium-args in package.json, but
    // node integration is always present in RPG Maker windows, so the
    // runtime's own inspector module can open the (CDP-compatible) V8
    // debugger ourselves. When `debug_bridge.json` ({"inspectPort": N})
    // exists next to the game executable or in www/, open the inspector
    // on 127.0.0.1:N; without the marker file this costs one fs check at
    // startup and the port is never opened.
    //
    // WARNING: on old runtimes inspector.open() is NOT a catchable error,
    // it is a native CHECK abort that kills the window silently (verified:
    // NW.js 0.29 / node 8.9). Only attempt it when both the node version
    // (>= 10.7 for inspector.open) and the NW.js version (>= 0.40, where
    // the inspector plumbing was rewritten) are new enough — older builds
    // are served by the channel-C eval bridge instead.
    // ------------------------------------------------------------------
    var _inspOk = false;
    try {
        var _nmaj = parseInt(process.versions.node, 10) || 0;
        var _nmin = parseInt(String(process.versions.node).split(".")[1],
                             10) || 0;
        var _nwv = process.versions.nwjs ||
                   process.versions["node-webkit"];
        _inspOk = (_nmaj > 10 || (_nmaj === 10 && _nmin >= 7)) &&
                  (!_nwv || parseFloat(String(_nwv)) >= 0.40);
    } catch (e) { _inspOk = false; }
    if (typeof require === "function" && _inspOk) {
        try {
            var _fs = require("fs");
            var _path = require("path");
            var _dirs = [];
            try { _dirs.push(_path.dirname(process.execPath)); } catch (e) {}
            try { _dirs.push(process.cwd()); } catch (e) {}
            _dirs.push(_path.join(process.cwd(), "www"));
            for (var _di = 0; _di < _dirs.length; _di++) {
                var _mf = _path.join(_dirs[_di], "debug_bridge.json");
                if (!_fs.existsSync(_mf)) { continue; }
                var _ms = _path.join(_dirs[_di], "debug_bridge.status");
                var _bcfg = JSON.parse(_fs.readFileSync(_mf, "utf8"));
                var _bport = parseInt(_bcfg && _bcfg.inspectPort, 10) || 9229;
                var _bhost = "127.0.0.1";
                try {
                    var _insp = require("inspector");
                    var _busy = (typeof _insp.url === "function" &&
                                 !!_insp.url());
                    if (typeof _insp.open === "function" && !_busy) {
                        // Defer: NW.js aborts the process when the
                        // inspector is started during plugin load (before
                        // window creation finishes). setTimeout only needs
                        // window/ScriptState to be live, which it is once
                        // plugins.js has run and Boot proceeds.
                        (function (_pp, _hh) {
                            setTimeout(function () {
                                try {
                                    _insp.open(_pp, _hh, false);
                                    _fs.writeFileSync(_ms, "[v1] opened " + _hh + ":" + _pp +
                                        " " + (typeof _insp.url === "function" ? String(_insp.url()) : ""));
                                    console.log(PLUGIN_NAME + ": inspector on " +
                                                _hh + ":" + _pp);
                                } catch (e) {
                                    try { _fs.writeFileSync(_ms, "[v1] failed: " + e); } catch (e1) {}
                                    console.log(PLUGIN_NAME +
                                        ": inspector failed: " + e);
                                }
                            }, 1500);
                        })(_bport, _bhost);
                    }
                } catch (e) { /* node too old for inspector module */ }
                break;
            }
        } catch (e) {
            /* best-effort only; keep the message (not the marker path: it
               can contain ":") so in-game console proxies can grep it */
            try { console.log(PLUGIN_NAME + ": bridge setup failed: " + e); }
            catch (e) {}
        }
    }

    var MIN_FONT = CFG.minFont;

    // Measured horizontal squeeze limits by font size and script. Take the
    // stricter display scale and the last measured size no larger than the
    // actual font. Unknown scripts retain their full width.
    var SQUEEZE_SIZES = [12, 14, 18];
    var SQUEEZE_FLOORS = [
        [0.85, 0.70, 0.55], // Latin
        [0.90, 0.80, 0.65], // Cyrillic
        [1, 0.85, 0.75]     // CJK
    ];
    var letters, squeezeScripts;
    try {
        letters = new RegExp("\\p{L}", "gu");
        squeezeScripts = [
            new RegExp("\\p{Script=Latin}", "u"),
            new RegExp("\\p{Script=Cyrillic}", "u"),
            new RegExp("[\\p{Script=Han}\\p{Script=Hiragana}\\p{Script=Katakana}]", "u")
        ];
    } catch (e) { /* older canvas engines retain full letter width */ }

    function squeezeFloor(text, size) {
        if (!squeezeScripts || size < SQUEEZE_SIZES[0]) return 1;
        var glyphs = text.match(letters);
        if (!glyphs) return 1;
        var sizeIndex = SQUEEZE_SIZES.length - 1;
        while (SQUEEZE_SIZES[sizeIndex] > size) sizeIndex--;
        var floor = 0;
        for (var i = 0; i < glyphs.length; i++) {
            var script = squeezeScripts.findIndex(function(script) { return script.test(glyphs[i]); });
            if (script < 0) return 1;
            floor = Math.max(floor, SQUEEZE_FLOORS[script][sizeIndex]);
            if (floor === 1) return floor;
        }
        return floor;
    }

    function nextFontSize(size, width, advance) {
        return Math.max(MIN_FONT, Math.min(Math.ceil(size) - 1, Math.floor(size * width / advance)));
    }

    // -- Shrink telemetry ----------------------------------------------------
    // Every auto-shrink is a window where the translation is wider/taller
    // than the original layout. Counts + worst ratio + sample texts land in
    // window.__tfitStats so the autopilot and QA can flag overflow-prone
    // strings; the caps keep it free on the hot draw path.
    var TFIT_STATS = { shrinks: 0, events: [], worst: 1 };
    window.__tfitStats = TFIT_STATS;
    function noteTfit(ratio, kind, winCls, text) {
        TFIT_STATS.shrinks++;
        if (ratio < TFIT_STATS.worst) { TFIT_STATS.worst = ratio; }
        if (TFIT_STATS.events.length < 500) {
            TFIT_STATS.events.push({
                ratio: Math.round(ratio * 100) / 100, kind: kind,
                win: winCls || "", text: String(text || "").slice(0, 160)
            });
        }
    }

    function overflowMonitor() {
        return typeof RPGMrtObserve !== "undefined" && RPGMrtObserve &&
            typeof RPGMrtObserve.overflowActive === "function" &&
            RPGMrtObserve.overflowActive() && RPGMrtObserve;
    }

    function measureDrawOverflow(bitmap, text, x, y, boxW, boxH, width, height, options) {
        var observer = overflowMonitor();
        // A window can draw while its contents are still being sized. An
        // empty canvas has no ink to clip, even if it is attached later.
        if (!observer || typeof text !== "string" || !text.trim() ||
            !(bitmap.width > 0 && bitmap.height > 0) ||
            ![x, y, boxW, boxH, width, height].every(isFinite)) { return; }
        var bounded = boxW > 0 && boxW < 0xffffff;
        var message = options.message;
        // Width at limits is the part left over after the allowed squeeze.
        var paintedWidth = options.paintWidth !== undefined ? options.paintWidth :
            bounded && options.plain ? Math.min(width, boxW) : width;
        var left = x;
        if (bounded && options.align === "right") { left += boxW - paintedWidth; }
        if (bounded && options.align === "center") { left += (boxW - paintedWidth) / 2; }
        var compression = width > 0 ? paintedWidth / width : 1;
        var inkLeft = left - (options.inkLeft || 0) * compression;
        var inkRight = left + (options.inkRight || width) * compression;
        var clipped = options.clipped && bounded;
        if (clipped) {
            inkLeft = Math.max(x, inkLeft);
            inkRight = Math.min(x + boxW, inkRight);
        }
        var clipRight = contentsRight(bitmap);
        // A plain draw that starts at or past the contents' right edge is
        // invisible in the source language too: an authored layout, not a
        // translation overflow.
        if (options.plain && x >= clipRight) { return; }
        var clipBottom = bitmap.height;
        // Likewise a rich draw that starts at or below the bottom edge:
        // YEP-style textWidthEx measures with drawTextEx at y = contents.height.
        // Plain draws there stay counted (a plugin's own wrapped extra line).
        if (!options.plain && y >= clipBottom) { return; }
        var owner = bitmapWindows.get(bitmap);
        if (owner && owner.origin && owner.innerHeight > 0 && !message) {
            // A scrolling viewport intentionally clips rows that straddle its
            // edges. Measure their ink against the backing bitmap instead.
            if (y >= owner.origin.y + owner.innerHeight || y + height <= owner.origin.y) { return; }
        }
        var overflow = {
            width: bounded ? (options.paintWidth !== undefined ? paintedWidth : width) - boxW : 0,
            limits: options.atLimits && bounded ? paintedWidth - boxW : 0,
            lines: message && !message.nativePages ? message.lines - message.capacity : 0,
            left: -inkLeft,
            right: inkRight - clipRight,
            top: -y,
            bottom: message && message.nativePages ? 0 : y + height - clipBottom,
            height: !message && !options.plain && boxH > 0 ? height - boxH : 0,
            cell: options.cellW === null ? 0 : (clipped ? Math.min(paintedWidth, boxW) : paintedWidth) - options.cellW
        };
        Object.keys(overflow).forEach(function(key) {
            overflow[key] = Math.round(Math.max(0, overflow[key]) * 100) / 100;
        });
        if (options.probeCell || Object.keys(overflow).some(function(key) { return overflow[key] > 0.5; })) {
            observer.recordOverflow(bitmap, {
                t: text, x: x, y: y, box: [bounded ? boxW : bitmap.width - x, boxH],
                size: bitmap.fontSize, floor: MIN_FONT, overflow: overflow
            }, options.probeCell ? (clipped ? Math.min(paintedWidth, boxW) : paintedWidth) : undefined);
        }
    }

    function plainInk(bitmap, context, text) {
        if (context && context.measureText && context.save && context.restore && bitmap._makeFontNameText) {
            context.save();
            try {
                context.font = bitmap._makeFontNameText();
                context.textBaseline = "alphabetic";
                context.textAlign = "left";
                return context.measureText(text);
            } finally { context.restore(); }
        }
        return { width: bitmap.measureTextWidth(text) };
    }

    function noop() {}

    // MZ has the textState renderer (createTextState/processAllText) on
    // Window_Base; MV does not, so measurement uses textWidth instead.
    var IS_MZ = typeof Window_Base.prototype.createTextState === "function" &&
        typeof Window_Base.prototype.processAllText === "function";

    var displayDepth = 0;
    var activeConversion = null;
    var rtlTarget = asBool(raw.rtl, false);

    function loadBackstop(value) {
        if (!value) { return null; }
        try {
            var table = JSON.parse(value);
            if (table.version !== 1 || !Array.isArray(table.exact) ||
                !Array.isArray(table.patterns)) {
                throw new Error("unsupported table version or shape");
            }
            var exact = Object.create(null);
            table.exact.forEach(function(row) { exact[row[0]] = row[1]; });
            var numeric = (table.numeric || []).map(function (row) {
                if (!validNumericPattern(row)) {
                    throw new Error("invalid numeric pattern");
                }
                return [row[0], row[1], true];
            });
            return { exact: exact, patterns: table.patterns.concat(numeric) };
        } catch (e) {
            console.warn(PLUGIN_NAME + ": backstop disabled (" + e.message + ")");
            return null;
        }
    }

    // Engine terms: words the core draws from its own code, such as the
    // name-entry page and OK commands. A row applies only to a window of the
    // named class or a subclass, so a word like "カナ" is never replaced in
    // any other window.
    function loadWindowTerms(value) {
        if (!value) { return null; }
        try {
            var windows = JSON.parse(value).windows;
            if (windows === undefined) { return null; }
            if (!windows || typeof windows !== "object" || Array.isArray(windows)) {
                throw new Error("invalid window terms");
            }
            var terms = [];
            Object.keys(windows).forEach(function (cls) {
                if (!/^[A-Za-z_$][A-Za-z0-9_$]*$/.test(cls) || !Array.isArray(windows[cls])) {
                    throw new Error("invalid window terms");
                }
                var rows = Object.create(null);
                windows[cls].forEach(function (row) {
                    if (!Array.isArray(row) || row.length !== 2 || !row.every(function (part) {
                        return typeof part === "string" && part && !/[\x00-\x1f\x7f-\x9f\\]/.test(part);
                    })) { throw new Error("invalid window term row"); }
                    rows[row[0]] = row[1];
                });
                terms.push({ cls: cls, rows: rows });
            });
            return terms.length ? terms : null;
        } catch (e) {
            console.warn(PLUGIN_NAME + ": engine terms disabled (" + e.message + ")");
            return null;
        }
    }

    var windowTerms = loadWindowTerms(raw.backstop);

    // The plain draw a window would make of its source text now.
    function plainFor(win, text) {
        var term = windowTerm(win, text);
        return term !== undefined ? term : substitute(text);
    }

    function windowTerm(win, text) {
        if (!windowTerms || typeof text !== "string" || !win) { return undefined; }
        var scope = typeof window !== "undefined" ? window : globalThis;
        for (var i = 0; i < windowTerms.length; i++) {
            var ctor = scope[windowTerms[i].cls];
            if (typeof ctor === "function" && win instanceof ctor &&
                Object.prototype.hasOwnProperty.call(windowTerms[i].rows, text)) {
                return windowTerms[i].rows[text];
            }
        }
        return undefined;
    }

    var backstopTable = loadBackstop(raw.backstop);
    var richLive = null;

    function liveCodeSignature(text, answer) {
        // The MV/MZ token grammar in src/engine/mvmz/text_codes.rs.
        var codes = /\\+[Nn](?:[1-5CcRr])?<[^>\r\n]*>|\\\\+[A-Za-z]*(?:\[[^[\]]*\])*|\\!|\\(?:[A-Za-z][A-Za-z0-9]*|[\\$.|^><{}%])?(?:\[[^[\]]*\])*|(?:if|en)\([^()]*\)|%[0-9]+|§(?:[0-9]+§)?/g;
        var all = [], fixed = [], prefixEnd = 0, match;
        while ((match = codes.exec(text)) !== null) {
            var code = match[0];
            var choice = /^(?:if|en)\(/.test(code);
            if (choice && match.index > 0 && /[A-Za-z0-9_]/.test(text[match.index - 1])) {
                continue;
            }
            if (choice && answer) {
                if (text.slice(prefixEnd, match.index).trim()) { return null; }
                prefixEnd = codes.lastIndex;
            }
            all.push(code);
            if (!/^(?:§|%[0-9]|\\[VNIP]\[|\\G$)/i.test(code)) { fixed.push(code); }
        }
        return JSON.stringify([all.sort(), fixed]);
    }

    function validRichLive(pair) {
        if (!Array.isArray(pair) || pair.length !== 2 || !pair.every(function(text) {
            return typeof text === "string" && !/[\x00-\x09\x0b-\x1f\x7f-\x9f]/.test(text);
        }) || pair[0] === pair[1] || pair[0].indexOf("\\") < 0) { return false; }
        var source = pair[0].split("\n"), answer = pair[1].split("\n");
        return source.length === answer.length && source.every(function(line, i) {
            return (line.trim() === "") === (answer[i].trim() === "");
        }) && liveCodeSignature(pair[0], false) === liveCodeSignature(pair[1], true);
    }

    function substituteRaw(text) {
        if (!richLive || typeof text !== "string") { return text; }
        var answer = richLive[text];
        return answer === undefined ? text : answer;
    }

    function liveParts(parts) {
        if (!Array.isArray(parts) || parts.length < 3 || parts.length % 2 !== 1) {
            throw new Error("invalid pattern");
        }
        return parts.reduce(function (slots, part, index) {
            if (index % 2 === 0) {
                if (typeof part !== "string" || (index > 0 && index < parts.length - 1 && !part) ||
                    /[\x00-\x09\x0b-\x1f\x7f-\x9f\\]/.test(part)) {
                    throw new Error("invalid pattern literal");
                }
            } else {
                if (typeof part !== "number" || part % 1 !== 0 || part < 0 || part >= 8) {
                    throw new Error("invalid pattern slot");
                }
                slots.push(part);
            }
            return slots;
        }, []).sort().join(",");
    }

    function validPattern(pattern) {
        return Array.isArray(pattern) && pattern.length === 2 &&
            liveParts(pattern[0]) === liveParts(pattern[1]);
    }

    function validNumericPattern(pattern) {
        if (!validPattern(pattern)) { return false; }
        var slots = liveParts(pattern[0]);
        return slots === "0" || slots === "0,1";
    }

    function patternKey(pattern) {
        return JSON.stringify([pattern[0], !!pattern[2]]);
    }

    function applyLiveRow(row, patternIndices) {
        if (!row || row.v !== 1) { throw new Error("unsupported live table version"); }
        if (Object.keys(row).length === 2 && validRichLive(row.rich)) {
            if (!richLive) { richLive = Object.create(null); }
            richLive[row.rich[0]] = row.rich[1];
            return;
        }
        if (!backstopTable) { backstopTable = { exact: Object.create(null), patterns: [] }; }
        if (Object.keys(row).length === 2 && Array.isArray(row.exact) && row.exact.length === 2 &&
            row.exact.every(function (part) {
                return typeof part === "string" && !/[\x00-\x09\x0b-\x1f\x7f-\x9f\\]/.test(part);
            }) && row.exact[0].split("\n").length === row.exact[1].split("\n").length) {
            backstopTable.exact[row.exact[0]] = row.exact[1];
        } else if (Object.keys(row).length === 2 &&
            (validPattern(row.pattern) || (validNumericPattern(row.numeric)))) {
            var pattern = row.numeric ? [row.numeric[0], row.numeric[1], true] : row.pattern;
            var key = patternKey(pattern);
            if (patternIndices[key] === undefined) {
                patternIndices[key] = backstopTable.patterns.length;
            }
            backstopTable.patterns[patternIndices[key]] = pattern;
        } else {
            throw new Error("invalid live table row");
        }
    }

    function pollLiveTable() {
        if (typeof require !== "function" || typeof process === "undefined") { return; }
        var timer, failed = false;
        function stop() {
            if (failed) { return; }
            failed = true;
            try {
                if (timer !== undefined) { clearInterval(timer); }
                if (typeof window.__rpgmrtLiveTableError === "function") {
                    window.__rpgmrtLiveTableError();
                } else {
                    console.warn(PLUGIN_NAME + ": live translations could not be read");
                }
            } catch (e) { /* A diagnostic must not interrupt the game. */ }
        }
        try {
            var fs = require("fs");
            var path = require("path");
            var root = process.cwd();
            while (!fs.existsSync(path.join(root, ".rpgmrt-source"))) {
                var parent = path.dirname(root);
                if (parent === root) { return; }
                root = parent;
            }
            var file = path.join(root, "rpgmrt-live.jsonl");
            // MV's older NW.js bundles predate Buffer.alloc and Buffer.from.
            // readSync fills the scratch bytes before any are inspected.
            var buffer = typeof Buffer.alloc === "function" ? Buffer.alloc(65536) : new Buffer(65536);
            var offset = 0, tail = buffer.slice(0, 0);
            var device, inode;
            var patternIndices = Object.create(null);
            if (backstopTable) {
                backstopTable.patterns.forEach(function (row, index) {
                    patternIndices[patternKey(row)] = index;
                });
            }
            function lineEnd(bytes, start) {
                if (typeof bytes.indexOf === "function" && typeof Buffer.alloc === "function") {
                    return bytes.indexOf(10, start);
                }
                for (; start < bytes.length; start++) {
                    if (bytes[start] === 10) { return start; }
                }
                return -1;
            }
            function poll() {
                if (failed) { return; }
                try {
                    var info;
                    try { info = fs.lstatSync(file); }
                    catch (e) { if (e.code === "ENOENT" && offset === 0) { return; } throw e; }
                    if (!info.isFile()) { throw new Error("invalid live table"); }
                    if (info.dev !== device || info.ino !== inode || info.size < offset) {
                        // The writer compacted the effective rows into a new file.
                        offset = 0;
                        tail = buffer.slice(0, 0);
                        device = info.dev;
                        inode = info.ino;
                    }
                    if (info.size === offset) {
                        if (tail.length) { throw new Error("incomplete live table row"); }
                        return;
                    }
                    var fd = fs.openSync(file, "r");
                    var applied = 0;
                    try {
                        var opened = fs.fstatSync(fd);
                        if (opened.dev !== device || opened.ino !== inode) { return; }
                        // Read only appended bytes, with a bound on work per poll.
                        var limit = Math.min(info.size, offset + 1048576);
                        while (offset < limit) {
                            var count = fs.readSync(fd, buffer, 0, Math.min(buffer.length, limit - offset), offset);
                            if (!count) { throw new Error("live table shortened"); }
                            offset += count;
                            var bytes = Buffer.concat([tail, buffer.slice(0, count)]);
                            var start = 0, end;
                            while ((end = lineEnd(bytes, start)) !== -1) {
                                var rawRow = bytes.slice(start, end);
                                var row = rawRow.toString("utf8");
                                var encoded = typeof Buffer.from === "function" ?
                                    Buffer.from(row, "utf8") : new Buffer(row, "utf8");
                                if (!encoded.equals(rawRow)) {
                                    throw new Error("invalid live table encoding");
                                }
                                applyLiveRow(JSON.parse(row), patternIndices);
                                applied++;
                                start = end + 1;
                            }
                            tail = bytes.slice(start);
                            if (tail.length > 1048576) { throw new Error("live table row too long"); }
                        }
                    } finally { fs.closeSync(fd); }
                    installDisplayBackstop();
                    if (domBackstop && document.body) translateDom(document.body);
                    // Text already on screen was drawn before its answer
                    // arrived; redraw what can be redrawn safely.
                    if (applied) {
                        try { liveRedraw(); }
                        catch (e) { /* A redraw must not stop the live table. */ }
                    }
                } catch (e) { stop(); }
            }
            poll();
            if (!failed) { timer = setInterval(poll, 500); }
        } catch (e) { stop(); }
    }

    // While Translate runs, report which map the player is on and which
    // authored lines appear untranslated, so those scenes are asked first.
    // RPGMrt creates rpgmrt-events.jsonl beside the live table when the
    // session starts and removes it at the end; without it nothing is written.
    var playEvents = { note: function() {}, map: function() {}, stale: function() {} };
    function installPlayEvents() {
        if (typeof require !== "function" || typeof process === "undefined") { return; }
        var fs, file;
        try {
            fs = require("fs");
            var path = require("path");
            var root = process.cwd();
            while (!fs.existsSync(path.join(root, ".rpgmrt-source"))) {
                var parent = path.dirname(root);
                if (parent === root) { return; }
                root = parent;
            }
            file = path.join(root, "rpgmrt-events.jsonl");
        } catch (e) { return; }
        var active = false, broken = false, lastMap = 0, queue = [], written = 0;
        var seen = Object.create(null), seenCount = 0;
        function currentMap() {
            try {
                if (typeof $gameMap !== "undefined" && $gameMap && $gameMap.mapId) {
                    return Number($gameMap.mapId()) || 0;
                }
            } catch (e) { /* no map yet */ }
            return 0;
        }
        function flush() {
            if (broken || !queue.length) { return; }
            var rows = queue.splice(0, queue.length);
            try {
                var info = fs.lstatSync(file);
                // A capped, regular file only: a runaway session stops reporting.
                if (!info.isFile() || info.size > 1048576) { return; }
                fs.appendFileSync(file, rows.map(function(row) {
                    return JSON.stringify(row) + "\n";
                }).join(""));
                written = fs.lstatSync(file).size;
            } catch (e) {
                if (!e || e.code !== "ENOENT") { broken = true; }
                active = false;
            }
        }
        function check() {
            var now, size = 0;
            try {
                var info = fs.lstatSync(file);
                now = info.isFile();
                size = info.size;
            } catch (e) { now = false; }
            // RPGMrt empties the file when the next session starts.
            if (now && (!active || size < written)) {
                written = 0;
                // A new session: report the map the player is already on.
                seen = Object.create(null);
                seenCount = 0;
                lastMap = 0;
                active = true;
                playEvents.map(currentMap());
            }
            active = now;
            if (!active) { queue.length = 0; }
            flush();
        }
        playEvents.map = function(id) {
            if (!active || !(id > 0) || id === lastMap) { return; }
            lastMap = id;
            queue.push({ v: 1, map: id });
            flush();
        };
        playEvents.note = function(text) {
            if (!active || typeof text !== "string" || !text || text.length > 2000 ||
                substituteRaw(text) !== text || substitute(text) !== text) { return; }
            if (seen[text]) { return; }
            if (seenCount >= 5000) { return; }
            seen[text] = 1;
            seenCount++;
            if (queue.length < 256) { queue.push({ v: 1, line: text }); }
        };
        // An answer arrived for text the plugin could not redraw.
        playEvents.stale = function(text, draw) {
            if (!active || typeof text !== "string" || !text || text.length > 2000) { return; }
            var key = "\u0001" + text;
            if (seen[key]) { return; }
            if (seenCount >= 5000) { return; }
            seen[key] = 1;
            seenCount++;
            if (queue.length < 256) { queue.push({ v: 1, stale: text, draw: String(draw) }); }
            flush();
        };
        // A timer chain separate from the live poll, which stops on a bad row.
        function tick() {
            try { check(); } catch (e) { broken = true; }
            if (!broken && typeof setTimeout === "function") { setTimeout(tick, 2500); }
        }
        tick();
    }

    if (typeof Scene_Map !== "undefined" && Scene_Map.prototype.onMapLoaded) {
        var mapLoaded = Scene_Map.prototype.onMapLoaded;
        Scene_Map.prototype.onMapLoaded = function() {
            var result = mapLoaded.apply(this, arguments);
            try {
                if (typeof $gameMap !== "undefined" && $gameMap && $gameMap.mapId) {
                    playEvents.map(Number($gameMap.mapId()) || 0);
                }
            } catch (e) { /* reporting must not interrupt the game */ }
            return result;
        };
    }

    function matchParts(parts, text, numeric) {
        if (text.indexOf(parts[0]) !== 0) { return null; }
        var offset = parts[0].length;
        var slots = [];
        for (var i = 1; i < parts.length; i += 2) {
            var following = parts[i + 1];
            var end = text.length - following.length;
            if (i + 2 < parts.length) {
                end = text.indexOf(following, offset + 1);
                // Two possible anchors are ambiguous. Reject without
                // backtracking over every partition of a long live name.
                if (end < 0 || text.indexOf(following, end + 1) >= 0) {
                    return null;
                }
            }
            if (end <= offset || end - offset > 128 ||
                text.slice(end, end + following.length) !== following) {
                return null;
            }
            var value = text.slice(offset, end);
            if (value !== value.trim() || /[\x00-\x1f\x7f-\x9f\\]/.test(value) ||
                (numeric && !/^[0-9]{1,9}$/.test(value))) {
                return null;
            }
            var id = parts[i];
            if (slots[id] !== undefined && slots[id] !== value) { return null; }
            slots[id] = value;
            offset = end + following.length;
        }
        return offset === text.length ? slots : null;
    }

    function substitute(text) {
        if (!backstopTable || typeof text !== "string" || !text) { return text; }
        var exact = backstopTable.exact[text];
        if (exact !== undefined) { return exact; }
        // Only unformatted display text can match a live-value pattern.
        if (/[\x00-\x1f\\]/.test(text)) { return text; }
        var answer;
        for (var i = 0; i < backstopTable.patterns.length; i++) {
            var pattern = backstopTable.patterns[i];
            var slots = matchParts(pattern[0], text, pattern[2]);
            if (slots) {
                var replacement = pattern[1].map(function(part) {
                    return typeof part === "number" ? slots[part] : part;
                }).join("");
                if (answer !== undefined && answer !== replacement) { return text; }
                answer = replacement;
            }
        }
        return answer === undefined ? text : answer;
    }

    // Raster and scene-graph APIs use plain display strings, with no RPG
    // escape processing. A bitmap font can display only its registered glyphs.
    function withinRichDisplay() {
        return inBitmapFit || inTextExMeasure || inRichDraw ||
            (activeConversion && activeConversion.rawMessageLines);
    }

    // PIXI.BitmapText (pixi v5, MZ) or PIXI.extras.BitmapText (pixi v4, MV).
    // Each pixi answers the other name with a deprecation getter that logs a
    // console warning, so only a data property or an enumerable accessor (a
    // module re-export) counts; the deprecation getters are non-enumerable.
    function bitmapTextClass() {
        function plain(owner, key) {
            for (var at = owner; at; at = Object.getPrototypeOf(at)) {
                var found = Object.getOwnPropertyDescriptor(at, key);
                if (found) return ("value" in found || found.enumerable) ? owner[key] : undefined;
            }
            return undefined;
        }
        return plain(PIXI, "BitmapText") || plain(plain(PIXI, "extras"), "BitmapText");
    }

    function displayReplacement(text, route, receiver) {
        if (withinRichDisplay()) return text;
        var replacement = substitute(text);
        if (replacement === text || route !== "bitmap-font") { return replacement; }
        var type = bitmapTextClass();
        var fonts = (PIXI.BitmapFont && PIXI.BitmapFont.available) || (type && type.fonts);
        var name = receiver._fontName || (receiver._font && receiver._font.name);
        var glyphs = fonts && fonts[name] && fonts[name].chars;
        if (!glyphs) { return text; }
        for (var i = 0; i < replacement.length; i++) {
            var code = replacement.charCodeAt(i);
            if (code !== 10 && code !== 13 && !glyphs[code]) { return text; }
        }
        return replacement;
    }
    window.__rpgmrtDisplayText = displayReplacement;

    function canvasAlignment(context) {
        var align = context.textAlign;
        if (align === "center") return 0.5;
        if (align === "right" || (align === "start" && context.direction === "rtl") ||
            (align === "end" && context.direction !== "rtl")) return 1;
        return 0;
    }

    function canvasFit(context, args, draw, capture) {
        var text = args[0], x = Number(args[1]), y = Number(args[2]);
        var explicit = args[3] !== undefined;
        var width = explicit ? Number(args[3]) : 0;
        var font = context.font;
        var size = Number((/(\d+(?:\.\d+)?)px\b/.exec(font) || [0, 0])[1]);
        var saved = false, clipped = false, incident;
        try {
            if (CFG.enabled && CFG.fitSingle && !withinRichDisplay() && !pixiTextUpdating &&
                typeof text === "string" && text && size > 0 && isFinite(x) && isFinite(y) &&
                context.measureText && context.save && context.restore) {
                var anchor = canvasAlignment(context);
                var matrix = context.getTransform && context.getTransform();
                if (!explicit && matrix && matrix.a > 0 && !matrix.b && !matrix.c && context.canvas) {
                    var left = x + matrix.e / matrix.a;
                    var right = context.canvas.width / matrix.a - left;
                    width = anchor === 0.5 ? 2 * Math.min(left, right) : anchor ? left : right;
                }
                if (width > 0 && isFinite(width)) {
                    var ink = context.measureText(text).width;
                    if (ink > width) {
                        context.save();
                        saved = true;
                        while (ink > width && size > MIN_FONT) {
                            size = nextFontSize(size, width, ink);
                            context.font = font.replace(/\d+(?:\.\d+)?px\b/, size + "px");
                            ink = context.measureText(text).width;
                        }
                        if (ink > width) {
                            var paintWidth = Math.max(width, ink * squeezeFloor(text, size));
                            if (paintWidth > width) {
                                clipped = clipText(context, x - width * anchor, width, 2e6, -1e6);
                                if (clipped) incident = {
                                    box: [width, size], size: size, floor: MIN_FONT,
                                    overflow: { limits: paintWidth - width }
                                };
                            }
                            args[3] = paintWidth;
                            args.length = Math.max(args.length, 4);
                        }
                    }
                }
            }
            var result = draw.apply(context, args);
            if (capture) capture(incident);
            return result;
        } finally {
            if (clipped) context.restore();
            if (saved) context.restore();
        }
    }
    window.__rpgmrtCanvasFit = canvasFit;

    var domBackstop;
    var domReplacements = new WeakMap();
    var richDomText = new WeakMap();
    var collectingRichDom = false;
    function translateDom(root, alreadyTranslated) {
        if (root.nodeType === 1 && (/^(SCRIPT|STYLE|TITLE|INPUT|TEXTAREA|SELECT|OPTION|NOSCRIPT)$/.test(root.tagName) ||
                root.isContentEditable)) { return; }
        if (root.nodeType === 3) {
            if (!root.parentElement || root.parentElement.isContentEditable ||
                    /^(SCRIPT|STYLE|TITLE|INPUT|TEXTAREA|SELECT|OPTION|NOSCRIPT)$/.test(root.parentElement.tagName)) { return; }
            if (alreadyTranslated) {
                richDomText.set(root, root.data);
                return;
            }
            if (richDomText.get(root) === root.data) { return; }
            richDomText.delete(root);
            var previous = domReplacements.get(root);
            var source = previous && root.data === previous.display ? previous.source : root.data;
            var replacement = substitute(source.trim());
            if (replacement === source.trim()) { replacement = source; }
            else { replacement = source.replace(/\S[\s\S]*\S|\S/, function() { return replacement; }); }
            if (replacement !== root.data) {
                domReplacements.set(root, { source: source, display: replacement });
                root.data = replacement;
            }
            return;
        }
        for (var child = root.firstChild; child; child = child.nextSibling) {
            translateDom(child, alreadyTranslated);
        }
    }

    function translateDomRecords(records, alreadyTranslated) {
        records.forEach(function(record) {
            if (record.type === "characterData") { translateDom(record.target, alreadyTranslated); }
            else for (var i = 0; i < record.addedNodes.length; i++) {
                translateDom(record.addedNodes[i], alreadyTranslated);
            }
        });
    }

    function beginRichDomDraw() {
        if (!domBackstop || !domBackstop.takeRecords || collectingRichDom) { return null; }
        try {
            var records = domBackstop.takeRecords();
            collectingRichDom = true;
            return records;
        } catch (e) { return null; }
    }

    function finishRichDomDraw(previous, translated) {
        if (!previous) { return; }
        collectingRichDom = false;
        // MutationObserver callbacks run after the engine's render scope.
        // Keep its translated nodes intact while leaving other pending DOM
        // writes eligible for the plain backstop.
        if (translated) try {
            translateDomRecords(domBackstop.takeRecords(), true);
        } catch (e) { /* DOM attribution must not interrupt the renderer. */ }
        if (previous.length) {
            Promise.resolve().then(function() {
                try { translateDomRecords(previous, false); }
                catch (e) { /* A redraw diagnostic must not reject the game promise queue. */ }
            });
        }
    }

    var displayBackstopInstalled = false;
    var pixiTextUpdating = 0;
    var pixiCanvasPaint = null;
    var displayFits = new WeakMap();
    var bitmapTextMasks = new WeakMap();
    window.__rpgmrtDisplayFit = function(text) { return displayFits.get(text); };

    function textAlignment(align) {
        return align === "right" ? 1 : align === "center" ? 0.5 : 0;
    }

    function pixiPaintPlan(text, size, width, advance, height) {
        if (!(advance > width)) return null;
        var ratio = Math.max(width / advance, squeezeFloor(text, size));
        var excess = Math.max(0, advance * ratio - width);
        var fit = excess > 0.5 ? {
            box: [width, height], size: size, floor: MIN_FONT, overflow: { limits: excess }
        } : null;
        return { ratio: ratio, excess: excess, fit: fit };
    }

    function drawPixiCanvas(context, draw, args) {
        var paint = pixiCanvasPaint;
        var clipped = clipText(context, paint.left, paint.width, 2e6, -1e6);
        try {
            if (paint.ratio < 1) {
                var advance = context.measureText(args[0]).width;
                if (advance > 0) {
                    args[1] = paint.left + (args[1] - paint.left) * paint.ratio;
                    args[3] = advance * paint.ratio;
                    args.length = Math.max(args.length, 4);
                }
            }
            args[1] -= paint.offset;
            return draw.apply(context, args);
        } finally {
            if (clipped) context.restore();
        }
    }

    function cropPixiTexture(receiver, width, style) {
        var texture = receiver._texture;
        if (style.trim || !texture || !texture._frame || !texture.trim || !texture.orig) return;
        var padding = Number(style.padding) || 0;
        var frameWidth = Math.ceil(width + padding * 2 + (Number(style.strokeThickness) || 0));
        if (texture._frame.width <= frameWidth) return;
        // PIXI anchors the sprite using orig, even when the canvas to its
        // right is transparent. Keep the anchor on the fitted text.
        texture._frame.width = texture.trim.width = frameWidth;
        texture.orig.width = frameWidth - padding * 2;
        var updateUvs = texture.updateUvs || texture._updateUvs;
        if (updateUvs) updateUvs.call(texture);
        if (receiver._onTextureUpdate) receiver._onTextureUpdate();
    }

    function fitPixiTexture(receiver, update, args) {
        var style = receiver._style;
        var metrics = PIXI.TextMetrics;
        var width = style && style.wordWrap && Number(style.wordWrapWidth);
        var size = style && Number(String(style.fontSize).replace(/px$/, ""));
        if (!(width > 0 && size > 0) || !metrics || !metrics.measureText || !style.clone || !receiver.context ||
            (args[0] === true && !receiver.dirty && receiver.localStyleID === style.styleID)) {
            return update.apply(receiver, args);
        }
        var text = receiver.text;
        var measure = metrics.measureText(text, style, true);
        var fittedStyle = style;
        while (measure.maxLineWidth > width && size > MIN_FONT) {
            if (fittedStyle === style) fittedStyle = style.clone();
            size = nextFontSize(size, width, measure.maxLineWidth);
            fittedStyle.fontSize = size;
            measure = metrics.measureText(text, fittedStyle, true);
        }
        var previousPaint = pixiCanvasPaint;
        var plan = pixiPaintPlan(text, size, width, measure.maxLineWidth, measure.height);
        if (!plan && fittedStyle === style) {
            displayFits.delete(receiver);
            return update.apply(receiver, args);
        }
        if (plan) {
            pixiCanvasPaint = {
                context: receiver.context, ratio: plan.ratio, width: width,
                left: (Number(fittedStyle.padding) || 0) + (Number(fittedStyle.strokeThickness) || 0) / 2,
                offset: plan.excess * textAlignment(style.align)
            };
        }
        if (fittedStyle !== style) {
            receiver._style = fittedStyle;
            receiver.dirty = true;
        }
        try {
            var result = update.apply(receiver, args);
            if (plan) cropPixiTexture(receiver, width, fittedStyle);
            if (plan && plan.fit) displayFits.set(receiver, plan.fit);
            else displayFits.delete(receiver);
            return result;
        } finally {
            pixiCanvasPaint = previousPaint;
            if (fittedStyle !== style) {
                receiver._style = style;
                receiver.localStyleID = style.styleID;
            }
        }
    }

    function fitBitmapText(receiver, update, args, enabled) {
        var previousMask = bitmapTextMasks.get(receiver);
        var mask = previousMask && previousMask.mask;
        if (mask) {
            previousMask.nodes.forEach(function(node) { if (node.mask === mask) node.mask = null; });
            if (mask.parent === receiver) receiver.removeChild(mask);
            previousMask.nodes = [];
        }
        var width = Number(receiver._maxWidth);
        var font = receiver._font || receiver;
        var sizeField = receiver._font ? "size" : "_fontSize";
        var size = Number(font[sizeField]);
        var result = update.apply(receiver, args);
        displayFits.delete(receiver);
        if (!enabled || !(width > 0 && size > 0 && receiver._textWidth > width) ||
            !(Array.isArray(receiver._glyphs) || Array.isArray(receiver._activePagesMeshData))) {
            return result;
        }
        var previous = font[sizeField];
        try {
            while (receiver._textWidth > width && size > MIN_FONT) {
                size = nextFontSize(size, width, receiver._textWidth);
                font[sizeField] = size;
                result = update.apply(receiver, args);
            }
        } finally {
            font[sizeField] = previous;
        }
        var plan = pixiPaintPlan(receiver.text, size, width, receiver._textWidth, receiver._textHeight);
        if (!plan) return result;
        var anchorX = receiver.anchor && receiver.anchor.x || 0;
        var anchorY = receiver.anchor && receiver.anchor.y || 0;
        var left = -width * anchorX;
        var offset = receiver._textWidth * anchorX * plan.ratio + left -
            plan.excess * textAlignment(receiver._font ? font.align : receiver._align);
        var nodes;
        if (Array.isArray(receiver._glyphs)) {
            // PIXI 4 and 5.2 create a sprite for each glyph.
            nodes = receiver._glyphs.filter(function(glyph) { return glyph.parent === receiver; });
            nodes.forEach(function(glyph) {
                glyph.position.x = glyph.position.x * plan.ratio + offset;
                glyph.scale.x *= plan.ratio;
            });
        } else {
            // PIXI 5.3 batches glyphs into one mesh per atlas page. Adjust
            // the active vertices; the native renderer rewrites them at
            // its next update, including when a pooled mesh is reused.
            nodes = receiver._activePagesMeshData.map(function(page) {
                var vertices = page.vertices;
                for (var i = 0; i < page.total * 8; i += 2) {
                    vertices[i] = vertices[i] * plan.ratio + offset;
                }
                page.mesh.geometry.getBuffer("aVertexPosition").update();
                return page.mesh;
            });
        }
        if (nodes.length && plan.excess > 0 && PIXI.Graphics &&
            nodes.every(function(node) { return !node.mask; })) {
            if (!mask) {
                mask = new PIXI.Graphics();
            }
            mask.clear();
            mask.beginFill(0xffffff);
            mask.drawRect(left, -receiver._textHeight * anchorY, width, receiver._textHeight);
            mask.endFill();
            receiver.addChild(mask);
            nodes.forEach(function(node) { node.mask = mask; });
            bitmapTextMasks.set(receiver, { mask: mask, nodes: nodes });
            if (plan.fit) displayFits.set(receiver, plan.fit);
        }
        if (nodes.length && (!plan.excess || (mask && mask.parent === receiver))) {
            receiver._textWidth = width;
        }
        return result;
    }

    function installDisplayBackstop() {
        if (backstopTable && !domBackstop && typeof document !== "undefined" &&
            typeof MutationObserver !== "undefined") {
            domBackstop = new MutationObserver(function(records) {
                try { translateDomRecords(records, false); }
                catch (e) { /* An unsupported DOM node must not interrupt the game. */ }
            });
            domBackstop.observe(document, { subtree: true, childList: true, characterData: true });
            if (document.body) { translateDom(document.body); }
        }
        if (displayBackstopInstalled || (!backstopTable && !(CFG.enabled && CFG.fitSingle))) return;
        displayBackstopInstalled = true;
        function canvas(proto) {
            ["fillText", "strokeText"].forEach(function(name) {
                var draw = proto[name];
                if (typeof draw !== "function") { return; }
                proto[name] = function(text) {
                    if (pixiCanvasPaint && pixiCanvasPaint.context === this) {
                        return drawPixiCanvas(this, draw, arguments);
                    }
                    if (!pixiTextUpdating && !overflowMonitor() && typeof text === "string") {
                        try { arguments[0] = displayReplacement(text, "canvas", this); }
                        catch (e) { /* Keep the original draw. */ }
                        return canvasFit(this, arguments, draw);
                    }
                    return draw.apply(this, arguments);
                };
            });
        }
        function pixi(type, route) {
            if (!type) { return; }
            var proto = type.prototype;
            var assigned = new WeakMap();
            // What the game assigned, for a substituted text: the game's own
            // reads of `text` get it back; RPGMrt's reads while drawing get
            // the text on screen.
            var given = new WeakMap();
            var descriptor = Object.getOwnPropertyDescriptor(proto, "text");
            if (descriptor && descriptor.configurable && descriptor.set) {
                var setter = descriptor.set;
                var getter = descriptor.get;
                descriptor.set = function(text) {
                    var raw = text;
                    if (!overflowMonitor() && typeof text === "string") {
                        try { text = displayReplacement(text, route, this); }
                        catch (e) { /* Preserve the setter contract. */ }
                        if (!liveRedrawing) { noteLooseDraw(this, raw, text, route); }
                    }
                    assigned.set(this, text);
                    if (raw !== text) { given.set(this, raw); } else { given.delete(this); }
                    return setter.call(this, text);
                };
                if (getter) {
                    descriptor.get = function() {
                        var shown = getter.call(this);
                        if (displayContext.depth || shown !== assigned.get(this) || !given.has(this)) {
                            return shown;
                        }
                        return given.get(this);
                    };
                }
                Object.defineProperty(proto, "text", descriptor);
            }
            var updateText = proto.updateText;
            if (typeof updateText === "function") {
                proto.updateText = function() {
                    pixiTextUpdating++;
                    displayContext.depth++;
                    try {
                        if (!overflowMonitor() && descriptor && descriptor.set) {
                            var text = this.text;
                            if (typeof text === "string" && assigned.get(this) !== text) {
                                this.text = text;
                            }
                        }
                        var fit = CFG.enabled && CFG.fitSingle && !withinRichDisplay();
                        if (route === "bitmap-font" && (fit || bitmapTextMasks.has(this))) {
                            return fitBitmapText(this, updateText, arguments, fit);
                        }
                        if (route === "pixi-text" && fit) return fitPixiTexture(this, updateText, arguments);
                        return updateText.apply(this, arguments);
                    }
                    finally { pixiTextUpdating--; displayContext.depth--; }
                };
            }
        }
        if (typeof CanvasRenderingContext2D !== "undefined") { canvas(CanvasRenderingContext2D.prototype); }
        if (typeof OffscreenCanvasRenderingContext2D !== "undefined") { canvas(OffscreenCanvasRenderingContext2D.prototype); }
        if (typeof PIXI !== "undefined") {
            pixi(PIXI.Text, "pixi-text");
            pixi(bitmapTextClass(), "bitmap-font");
        }
    }

    var RICH_CODE = /\x1b!|\x1b(?:[A-Z]+|[$.|^><{}\\])(?:\[[^\]\n\f]*\])?/i;
    var RICH_CODES = new RegExp(RICH_CODE.source, "gi");
    var RICH_EDGE = new RegExp("^(?:" + RICH_CODE.source + "|\\s)*|(?:" + RICH_CODE.source + "|\\s)*$", "gi");

    // A line drawn with formatting codes inside it (a coloured name, an
    // icon) is seen, and keyed, as its plain text. Swap the whole line when
    // its plain text has a row; the codes at its edges stay.
    function substituteShownLine(line) {
        if (line.indexOf("\x1b") < 0 || !backstopTable) { return line; }
        var shown = line.replace(RICH_CODES, "");
        var answer = substitute(shown);
        if (answer === shown) { answer = substitute(shown.trim()); }
        if (answer === shown || answer === shown.trim() || answer.indexOf("\n") >= 0) { return line; }
        var edges = line.match(RICH_EDGE) || [];
        // The colours inside the line marked words the answer orders
        // differently, so the swapped line takes none of them.
        function uncoloured(edge) { return (edge || "").replace(/\x1bC\[[^\]\n\f]*\]/gi, ""); }
        var head = uncoloured(edges[0]), tail = edges.length > 1 ? uncoloured(edges[edges.length - 1]) : "";
        return head + answer.trim() + tail;
    }

    function substituteRich(converted) {
        var replaced = substitute(converted);
        if (replaced !== converted || !backstopTable) { return replaced; }
        // The observer may see individual lines while the message window
        // asks the engine to concatenate them. Keep the original delimiters.
        // A whole line's answer comes first: a coloured name inside a log
        // line can have a row of its own, and swapping only that piece
        // would leave the rest of the line in the source language.
        return converted.split(/([\n\f])/).map(function(line) {
            if (line === "\n" || line === "\f") { return line; }
            var whole = substituteShownLine(line);
            return whole !== line ? whole : substituteSpans(line);
        }).join("");
    }

    function substituteSpans(line) {
        return line.split(/(\x1b!|\x1b(?:[A-Z]+|[$.|^><{}\\])(?:\[[^\]\n\f]*\])?)/i).map(function(span) {
            if (/[\n\f\x1b]/.test(span)) { return span; }
            var replacement = substitute(span);
            if (replacement === span) { return span; }
            // Space adjacent to a formatting escape is visible too. Keep
            // it even when the translation service trimmed the span's edges.
            return /^\s*/.exec(span)[0] + replacement.trim() + /\s*$/.exec(span)[0];
        }).join("");
    }

    function parseRange(record) {
        var match = /^([0-9a-f]+)(?:-([0-9a-f]+))?([A-Z0-9]+)$/.exec(record);
        return [parseInt(match[1], 16), parseInt(match[2] || match[1], 16), match[3]];
    }
    // Unicode 17 Line_Break and assigned Bidi_Class R/AL ranges from ICU 78.
    /*
     * UNICODE LICENSE V3
     *
     * COPYRIGHT AND PERMISSION NOTICE
     *
     * Copyright © 2016-2025 Unicode, Inc.
     *
     * NOTICE TO USER: Carefully read the following legal agreement. BY
     * DOWNLOADING, INSTALLING, COPYING OR OTHERWISE USING DATA FILES, AND/OR
     * SOFTWARE, YOU UNEQUIVOCALLY ACCEPT, AND AGREE TO BE BOUND BY, ALL OF THE
     * TERMS AND CONDITIONS OF THIS AGREEMENT. IF YOU DO NOT AGREE, DO NOT
     * DOWNLOAD, INSTALL, COPY, DISTRIBUTE OR USE THE DATA FILES OR SOFTWARE.
     *
     * Permission is hereby granted, free of charge, to any person obtaining a
     * copy of data files and any associated documentation (the "Data Files") or
     * software and any associated documentation (the "Software") to deal in the
     * Data Files or Software without restriction, including without limitation
     * the rights to use, copy, modify, merge, publish, distribute, and/or sell
     * copies of the Data Files or Software, and to permit persons to whom the
     * Data Files or Software are furnished to do so, provided that either (a)
     * this copyright and permission notice appear with all copies of the Data
     * Files or Software, or (b) this copyright and permission notice appear in
     * associated Documentation.
     *
     * THE DATA FILES AND SOFTWARE ARE PROVIDED "AS IS", WITHOUT WARRANTY OF ANY
     * KIND, EXPRESS OR IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF
     * MERCHANTABILITY, FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT OF
     * THIRD PARTY RIGHTS.
     *
     * IN NO EVENT SHALL THE COPYRIGHT HOLDER OR HOLDERS INCLUDED IN THIS NOTICE
     * BE LIABLE FOR ANY CLAIM, OR ANY SPECIAL INDIRECT OR CONSEQUENTIAL DAMAGES,
     * OR ANY DAMAGES WHATSOEVER RESULTING FROM LOSS OF USE, DATA OR PROFITS,
     * WHETHER IN AN ACTION OF CONTRACT, NEGLIGENCE OR OTHER TORTIOUS ACTION,
     * ARISING OUT OF OR IN CONNECTION WITH THE USE OR PERFORMANCE OF THE DATA
     * FILES OR SOFTWARE.
     *
     * Except as contained in this notice, the name of a copyright holder shall
     * not be used in advertising or otherwise to promote the sale, use or other
     * dealings in these Data Files or Software without prior written
     * authorization of the copyright holder.
     *
     * SPDX-License-Identifier: Unicode-3.0
     */

    var LINE_BREAK = (
        "0-8CM 9BA aLF b-cBK dCR e-1fCM 20SP 21EX 22QU " +
        "24PR 25PO 27QU 28OP 29CP 2bPR 2cIS 2dHY 2eIS " +
        "2fSY 30-39NU 3a-3bIS 3fEX 5bOP 5cPR 5dCP 7bOP 7cBA " +
        "7dCL 7f-84CM 85NL 86-9fCM a0GL a1OP a2PO a3-a5PR abQU " +
        "adBA b0PO b1PR b4BB bbQU bfOP 2c8BB 2ccBB 2dfBB " +
        "300-35bCM 35c-362GL 363-36fCM 37eIS 483-489CM 589IS 58aHY 58fPR 591-5bdCM " +
        "5beHY 5bfCM 5c1-5c2CM 5c4-5c5CM 5c6EX 5c7CM 5d0-5eaHL 5ef-5f2HL 600-605NU " +
        "609-60bPO 60c-60dIS 610-61aCM 61bEX 61cCM 61d-61fEX 64b-65fCM 660-669NU 66aPO " +
        "66b-66cNU 670CM 6d4EX 6d6-6dcCM 6ddNU 6df-6e4CM 6e7-6e8CM 6ea-6edCM 6f0-6f9NU " +
        "711CM 730-74aCM 7a6-7b0CM 7c0-7c9NU 7eb-7f3CM 7f8IS 7f9EX 7fdCM 7fe-7ffPR " +
        "816-819CM 81b-823CM 825-827CM 829-82dCM 859-85bCM 890-891NU 897-89fCM 8ca-8e1CM 8e2NU " +
        "8e3-903CM 93a-93cCM 93e-94fCM 951-957CM 962-963CM 964-965BA 966-96fNU 981-983CM 9bcCM " +
        "9be-9c4CM 9c7-9c8CM 9cb-9cdCM 9d7CM 9e2-9e3CM 9e6-9efNU 9f2-9f3PO 9f9PO 9fbPR " +
        "9feCM a01-a03CM a3cCM a3e-a42CM a47-a48CM a4b-a4dCM a51CM a66-a6fNU a70-a71CM " +
        "a75CM a81-a83CM abcCM abe-ac5CM ac7-ac9CM acb-acdCM ae2-ae3CM ae6-aefNU af1PR " +
        "afa-affCM b01-b03CM b3cCM b3e-b44CM b47-b48CM b4b-b4dCM b55-b57CM b62-b63CM b66-b6fNU " +
        "b82CM bbe-bc2CM bc6-bc8CM bca-bcdCM bd7CM be6-befNU bf9PR c00-c04CM c3cCM " +
        "c3e-c44CM c46-c48CM c4a-c4dCM c55-c56CM c62-c63CM c66-c6fNU c77BB c81-c83CM c84BB " +
        "cbcCM cbe-cc4CM cc6-cc8CM cca-ccdCM cd5-cd6CM ce2-ce3CM ce6-cefNU cf3CM d00-d03CM " +
        "d3b-d3cCM d3e-d44CM d46-d48CM d4a-d4dCM d57CM d62-d63CM d66-d6fNU d79PO d81-d83CM " +
        "dcaCM dcf-dd4CM dd6CM dd8-ddfCM de6-defNU df2-df3CM e01-e30SA e31CM e32-e33SA " +
        "e34-e3aCM e3fPR e40-e46SA e47-e4eCM e50-e59NU e5a-e5bBA e81-e82SA e84SA e86-e8aSA " +
        "e8c-ea3SA ea5SA ea7-eb0SA eb1CM eb2-eb3SA eb4-ebcCM ebdSA ec0-ec4SA ec6SA " +
        "ec8-eceCM ed0-ed9NU edc-edfSA f01-f04BB f06-f07BB f08GL f09-f0aBB f0bBA f0cGL " +
        "f0d-f11EX f12GL f14EX f18-f19CM f20-f29NU f34BA f35CM f37CM f39CM " +
        "f3aOP f3bCL f3cOP f3dCL f3e-f3fCM f71-f7eCM f7fBA f80-f84CM f85BA " +
        "f86-f87CM f8d-f97CM f99-fbcCM fbe-fbfBA fc6CM fd0-fd1BB fd2BA fd3BB fd9-fdaGL " +
        "1000-102aSA 102b-103eCM 103fSA 1040-1049NU 104a-104bBA 1050-1055SA 1056-1059CM 105a-105dSA 105e-1060CM " +
        "1061SA 1062-1064CM 1065-1066SA 1067-106dCM 106e-1070SA 1071-1074CM 1075-1081SA 1082-108dCM 108eSA " +
        "108fCM 1090-1099NU 109a-109dCM 109e-109fSA 1100-11ffKO 135d-135fCM 1361BA 1400HY 1680BA " +
        "169bOP 169cCL 16eb-16edBA 1712-1715CM 1732-1734CM 1735-1736BA 1752-1753CM 1772-1773CM 1780-17b3SA " +
        "17b4-17d3CM 17d4-17d5BA 17d6NS 17d7SA 17d8BA 17daBA 17dbPR 17dcSA 17ddCM " +
        "17e0-17e9NU 1802-1803EX 1804-1805BA 1806BB 1808-1809EX 180b-180dCM 180eGL 180fCM 1810-1819NU " +
        "1885-1886CM 18a9CM 1920-192bCM 1930-193bCM 1944-1945EX 1946-194fNU 1950-196dSA 1970-1974SA 1980-19abSA " +
        "19b0-19c9SA 19d0-19daNU 19de-19dfSA 1a17-1a1bCM 1a20-1a54SA 1a55-1a5eCM 1a60-1a7cCM 1a7fCM 1a80-1a89NU " +
        "1a90-1a99NU 1aa0-1aadSA 1ab0-1addCM 1ae0-1aeaCM 1aebGL 1b00-1b04CM 1b05-1b33AK 1b34-1b43CM 1b44VI " +
        "1b45-1b4cAK 1b4e-1b4fBA 1b50-1b59AS 1b5a-1b5bBA 1b5cID 1b5d-1b60BA 1b61-1b6aID 1b6b-1b73CM 1b74-1b7cID " +
        "1b7d-1b7fBA 1b80-1b82CM 1ba1-1badCM 1bb0-1bb9NU 1bc0-1be5AS 1be6-1bf1CM 1bf2-1bf3VF 1c24-1c37CM 1c3b-1c3fBA " +
        "1c40-1c49NU 1c50-1c59NU 1c7e-1c7fBA 1cd0-1cd2CM 1cd4-1ce8CM 1cedCM 1cf4CM 1cf7-1cf9CM 1dc0-1dccCM " +
        "1dcdGL 1dce-1dfbCM 1dfcGL 1dfd-1dffCM 1ffdBB 2000-2006BA 2007GL 2008-200aBA 200bZW " +
        "200cCM 200dZWJ 200e-200fCM 2010HY 2011GL 2012-2013HY 2014B2 2018-2019QU 201aOP " +
        "201b-201dQU 201eOP 201fQU 2024-2026IN 2027BA 2028-2029BK 202a-202eCM 202fGL 2030-2037PO " +
        "2039-203aQU 203c-203dNS 2044IS 2045OP 2046CL 2047-2049NS 2056BA 2057PO 2058-205bBA " +
        "205d-205fBA 2060WJ 2066-206fCM 207dOP 207eCL 208dOP 208eCL 20a0-20a6PR 20a7PO " +
        "20a8-20b5PR 20b6PO 20b7-20baPR 20bbPO 20bc-20bdPR 20bePO 20bfPR 20c0PO 20c1-20cfPR " +
        "20d0-20f0CM 2103PO 2109PO 2116PR 2212-2213PR 22efIN 2308OP 2309CL 230aOP " +
        "230bCL 231a-231bID 2329OP 232aCL 23f0-23f3ID 2600-2603ID 2614-2615ID 2618ID 261a-261cID " +
        "261dEB 261e-261fID 2639-263bID 2668ID 267fID 26bd-26c8ID 26cdID 26cf-26d1ID 26d3-26d4ID " +
        "26d8-26d9ID 26dcID 26df-26e1ID 26eaID 26f1-26f5ID 26f7-26f8ID 26f9EB 26faID 26fd-2704ID " +
        "2708-2709ID 270a-270dEB 275b-2760QU 2762-2763EX 2764ID 2768OP 2769CL 276aOP 276bCL " +
        "276cOP 276dCL 276eOP 276fCL 2770OP 2771CL 2772OP 2773CL 2774OP " +
        "2775CL 27c5OP 27c6CL 27e6OP 27e7CL 27e8OP 27e9CL 27eaOP 27ebCL " +
        "27ecOP 27edCL 27eeOP 27efCL 2800BA 2983OP 2984CL 2985OP 2986CL " +
        "2987OP 2988CL 2989OP 298aCL 298bOP 298cCL 298dOP 298eCL 298fOP " +
        "2990CL 2991OP 2992CL 2993OP 2994CL 2995OP 2996CL 2997OP 2998CL " +
        "29d8OP 29d9CL 29daOP 29dbCL 29fcOP 29fdCL 2cef-2cf1CM 2cf9EX 2cfa-2cfcBA " +
        "2cfeEX 2cffBA 2d70BA 2d7fCM 2de0-2dffCM 2e00-2e0dQU 2e0e-2e15BA 2e17HY 2e18OP " +
        "2e19BA 2e1c-2e1dQU 2e20-2e21QU 2e22OP 2e23CL 2e24OP 2e25CL 2e26OP 2e27CL " +
        "2e28OP 2e29CL 2e2a-2e2dBA 2e2eEX 2e30-2e31BA 2e33-2e34BA 2e3a-2e3bB2 2e3c-2e3eBA 2e40HY " +
        "2e41BA 2e42OP 2e43-2e4aBA 2e4cBA 2e4e-2e4fBA 2e53-2e54EX 2e55OP 2e56CP 2e57OP " +
        "2e58CP 2e59OP 2e5aCP 2e5bOP 2e5cCP 2e5dHY 2e80-2e99ID 2e9b-2ef3ID 2f00-2fd5ID " +
        "2ff0-2fffID 3000BA 3001-3002CL 3003-3004ID 3005NS 3006-3007ID 3008OP 3009CL 300aOP " +
        "300bCL 300cOP 300dCL 300eOP 300fCL 3010OP 3011CL 3012-3013ID 3014OP " +
        "3015CL 3016OP 3017CL 3018OP 3019CL 301aOP 301bCL 301cNS 301dOP " +
        "301e-301fCL 3020-3029ID 302a-302fCM 3030-3034ID 3035CM 3036-303aID 303b-303cNS 303d-303fID 3041NS " +
        "3042ID 3043NS 3044ID 3045NS 3046ID 3047NS 3048ID 3049NS 304a-3062ID " +
        "3063NS 3064-3082ID 3083NS 3084ID 3085NS 3086ID 3087NS 3088-308dID 308eNS " +
        "308f-3094ID 3095-3096NS 3099-309aCM 309b-309eNS 309fID 30a0-30a1NS 30a2ID 30a3NS 30a4ID " +
        "30a5NS 30a6ID 30a7NS 30a8ID 30a9NS 30aa-30c2ID 30c3NS 30c4-30e2ID 30e3NS " +
        "30e4ID 30e5NS 30e6ID 30e7NS 30e8-30edID 30eeNS 30ef-30f4ID 30f5-30f6NS 30f7-30faID " +
        "30fb-30feNS 30ffID 3105-312fID 3131-318eID 3190-31e5ID 31efID 31f0-31ffNS 3200-321eID 3220-3247ID " +
        "3250-4dbfID 4e00-a014ID a015NS a016-a48cID a490-a4c6ID a4fe-a4ffBA a60dBA a60eEX a60fBA " +
        "a620-a629NU a66f-a672CM a674-a67dCM a69e-a69fCM a6f0-a6f1CM a6f3-a6f7BA a802CM a806CM a80bCM " +
        "a823-a827CM a82cCM a838PO a874-a875BB a876-a877EX a880-a881CM a8b4-a8c5CM a8ce-a8cfBA a8d0-a8d9NU " +
        "a8e0-a8f1CM a8fcBB a8ffCM a900-a909NU a926-a92dCM a92e-a92fBA a947-a953CM a960-a97cKO a980-a983CM " +
        "a984-a9b2AK a9b3-a9bfCM a9c0VI a9c1-a9c6ID a9c7-a9c9BA a9ca-a9cdID a9cfBA a9d0-a9d9AS a9de-a9dfID " +
        "a9e0-a9e4SA a9e5CM a9e6-a9efSA a9f0-a9f9NU a9fa-a9feSA aa00-aa28AS aa29-aa36CM aa40-aa42BA aa43CM " +
        "aa44-aa4bBA aa4c-aa4dCM aa50-aa59AS aa5cID aa5d-aa5fBA aa60-aa7aSA aa7b-aa7dCM aa7e-aaafSA aab0CM " +
        "aab1SA aab2-aab4CM aab5-aab6SA aab7-aab8CM aab9-aabdSA aabe-aabfCM aac0SA aac1CM aac2SA " +
        "aadb-aadfSA aaeb-aaefCM aaf0-aaf1BA aaf5-aaf6CM abe3-abeaCM abebBA abec-abedCM abf0-abf9NU ac00-d7a3KO " +
        "d7b0-d7c6KO d7cb-d7fbKO f900-faffID fb1dHL fb1eCM fb1f-fb28HL fb2a-fb36HL fb38-fb3cHL fb3eHL " +
        "fb40-fb41HL fb43-fb44HL fb46-fb4fHL fd3eCL fd3fOP fdfcPO fe00-fe0fCM fe10-fe12CL fe13-fe14NS " +
        "fe15-fe16EX fe17OP fe18CL fe19IN fe20GL fe21CM fe22GL fe23CM fe24GL " +
        "fe25CM fe26-fe27GL fe28CM fe29GL fe2aCM fe2bGL fe2cCM fe2d-fe2eGL fe2fCM " +
        "fe30-fe34ID fe35OP fe36CL fe37OP fe38CL fe39OP fe3aCL fe3bOP fe3cCL " +
        "fe3dOP fe3eCL fe3fOP fe40CL fe41OP fe42CL fe43OP fe44CL fe45-fe46ID " +
        "fe47OP fe48CL fe49-fe4fID fe50CL fe51ID fe52CL fe54-fe55NS fe56-fe57EX fe58ID " +
        "fe59OP fe5aCL fe5bOP fe5cCL fe5dOP fe5eCL fe5f-fe66ID fe68ID fe69PR " +
        "fe6aPO fe6bID feffWJ ff01EX ff02-ff03ID ff04PR ff05PO ff06-ff07ID ff08OP " +
        "ff09CL ff0a-ff0bID ff0cCL ff0dID ff0eCL ff0f-ff19ID ff1a-ff1bNS ff1c-ff1eID ff1fEX " +
        "ff20-ff3aID ff3bOP ff3cID ff3dCL ff3e-ff5aID ff5bOP ff5cID ff5dCL ff5eID " +
        "ff5fOP ff60-ff61CL ff62OP ff63-ff64CL ff65NS ff66ID ff67-ff70NS ff71-ff9dID ff9e-ff9fNS " +
        "ffa0-ffbeID ffc2-ffc7ID ffca-ffcfID ffd2-ffd7ID ffda-ffdcID ffe0PO ffe1PR ffe2-ffe4ID ffe5-ffe6PR " +
        "fff9-fffbCM fffcCB 10100-10102BA 101fdCM 102e0CM 10376-1037aCM 1039fBA 103d0BA 104a0-104a9NU " +
        "10857BA 1091fBA 10a01-10a03CM 10a05-10a06CM 10a0c-10a0fCM 10a38-10a3aCM 10a3fCM 10a50-10a57BA 10ae5-10ae6CM " +
        "10af0-10af5BA 10af6IN 10b39-10b3fBA 10d24-10d27CM 10d30-10d39NU 10d40-10d49NU 10d69-10d6dCM 10d6eHY 10eab-10eacCM " +
        "10eadHY 10ed0BA 10efa-10effCM 10f46-10f50CM 10f82-10f85CM 11000-11002CM 11003-11004AP 11005-11037AK 11038-11045CM " +
        "11046VI 11047-11048BA 11049-1104dID 11052-11065ID 11066-1106fAS 11070CM 11071-11072AK 11073-11074CM 11075AK " +
        "1107fGL 11080-11082CM 110b0-110baCM 110bdNU 110be-110c1BA 110c2CM 110cdNU 110f0-110f9NU 11100-11102CM " +
        "11127-11134CM 11136-1113fNU 11140-11143BA 11145-11146CM 11173CM 11175BB 11180-11182CM 111b3-111c0CM 111c5-111c6BA " +
        "111c8BA 111c9-111ccCM 111ce-111cfCM 111d0-111d9NU 111dbBB 111dd-111dfBA 1122c-11237CM 11238-11239BA 1123b-1123cBA " +
        "1123eCM 11241CM 112a9BA 112df-112eaCM 112f0-112f9NU 11300-11303CM 11305-1130cAK 1130f-11310AK 11313-11328AK " +
        "1132a-11330AK 11332-11333AK 11335-11339AK 1133b-1133cCM 1133dBA 1133e-11344CM 11347-11348CM 1134b-1134cCM 1134dVI " +
        "11350AS 11357CM 1135dBA 1135e-1135fAS 11360-11361AK 11362-11363CM 11366-1136cCM 11370-11374CM 11380-11389AS " +
        "1138bAS 1138eAS 11390-11391AS 11392-113b5AK 113b7ID 113b8-113c0CM 113c2CM 113c5CM 113c7-113caCM " +
        "113cc-113cfCM 113d0VI 113d1AP 113d2CM 113d3-113d5ID 113d7-113d8ID 113e1-113e2CM 11435-11446CM 1144b-1144eBA " +
        "11450-11459NU 1145a-1145bBA 1145eCM 114b0-114c3CM 114d0-114d9NU 115af-115b5CM 115b8-115c0CM 115c1BB 115c2-115c3BA " +
        "115c4-115c5EX 115c9-115d7BA 115dc-115ddCM 11630-11640CM 11641-11642BA 11650-11659NU 11660-1166cBB 116ab-116b7CM 116c0-116c9NU " +
        "116d0-116e3NU 11700-1171aSA 1171d-1172bCM 11730-11739NU 1173a-1173bSA 1173c-1173eBA 1173f-11746SA 1182c-1183aCM 118e0-118e9NU " +
        "11900-11906AK 11909AK 1190c-11913AK 11915-11916AK 11918-1192fAK 11930-11935CM 11937-11938CM 1193b-1193dCM 1193eVI " +
        "1193fAP 11940CM 11941AP 11942-11943CM 11944-11946BA 11950-11959AS 119d1-119d7CM 119da-119e0CM 119e2BB " +
        "119e4CM 11a01-11a0aCM 11a33-11a39CM 11a3b-11a3eCM 11a3fBB 11a41-11a44BA 11a45BB 11a47CM 11a51-11a5bCM " +
        "11a8a-11a99CM 11a9a-11a9cBA 11a9e-11aa0BB 11aa1-11aa2BA 11b00-11b09BB 11b60-11b67CM 11bf0-11bf9NU 11c2f-11c36CM 11c38-11c3fCM " +
        "11c41-11c45BA 11c50-11c59NU 11c70BB 11c71EX 11c92-11ca7CM 11ca9-11cb6CM 11d31-11d36CM 11d3aCM 11d3c-11d3dCM " +
        "11d3f-11d45CM 11d47CM 11d50-11d59NU 11d8a-11d8eCM 11d90-11d91CM 11d93-11d97CM 11da0-11da9NU 11de0-11de9NU 11ee0-11ef1AS " +
        "11ef2BA 11ef3-11ef6CM 11ef7-11ef8BA 11f00-11f01CM 11f02AP 11f03CM 11f04-11f10AK 11f12-11f33AK 11f34-11f3aCM " +
        "11f3e-11f41CM 11f42VI 11f43-11f44BA 11f45-11f4fID 11f50-11f59AS 11f5aCM 11fdd-11fe0PO 11fffBA 12470-12474BA " +
        "13258-1325aOP 1325b-1325dCL 13282CL 13286OP 13287CL 13288OP 13289CL 13379OP 1337a-1337bCL " +
        "1342fOP 13430-13436GL 13437OP 13438CL 13439-1343bGL 1343cOP 1343dCL 1343eOP 1343fCL " +
        "13440CM 13447-13455CM 145ceOP 145cfCL 16100-1611dAS 1611e-1612fCM 16130-16139AS 16a60-16a69NU 16a6e-16a6fBA " +
        "16ac0-16ac9NU 16af0-16af4CM 16af5BA 16b30-16b36CM 16b37-16b39BA 16b44BA 16b50-16b59NU 16d6e-16d6fBA 16d70-16d79NU " +
        "16e97-16e98BA 16f4fCM 16f51-16f87CM 16f8f-16f92CM 16fe0-16fe3NS 16fe4GL 16ff0-16ff1CM 16ff2-16ff3NS 16ff4-16ff6ID " +
        "17000-18affID 18d00-18d1eID 18d80-18df2ID 1b000-1b122ID 1b132NS 1b150-1b152NS 1b155NS 1b164-1b167NS 1b170-1b2fbID " +
        "1bc9d-1bc9eCM 1bc9fBA 1bca0-1bca3CM 1ccf0-1ccf9NU 1cf00-1cf2dCM 1cf30-1cf46CM 1d165-1d169CM 1d16d-1d182CM 1d185-1d18bCM " +
        "1d1aa-1d1adCM 1d242-1d244CM 1d7ce-1d7ffNU 1da00-1da36CM 1da3b-1da6cCM 1da75CM 1da84CM 1da87-1da8aBA 1da9b-1da9fCM " +
        "1daa1-1daafCM 1e000-1e006CM 1e008-1e018CM 1e01b-1e021CM 1e023-1e024CM 1e026-1e02aCM 1e08fCM 1e130-1e136CM 1e140-1e149NU " +
        "1e2aeCM 1e2ec-1e2efCM 1e2f0-1e2f9NU 1e2ffPR 1e4ec-1e4efCM 1e4f0-1e4f9NU 1e5ee-1e5efCM 1e5f1-1e5faNU 1e6e3CM " +
        "1e6e6CM 1e6ee-1e6efCM 1e6f5CM 1e8d0-1e8d6CM 1e944-1e94aCM 1e950-1e959NU 1e95e-1e95fOP 1ecacPO 1ecb0PO " +
        "1f000-1f0ffID 1f1ae-1f1e5ID 1f1e6-1f1ffRI 1f200-1f384ID 1f385EB 1f386-1f39bID 1f39e-1f3b4ID 1f3b7-1f3bbID 1f3bd-1f3c1ID " +
        "1f3c2-1f3c4EB 1f3c5-1f3c6ID 1f3c7EB 1f3c8-1f3c9ID 1f3ca-1f3ccEB 1f3cd-1f3faID 1f3fb-1f3ffEM 1f400-1f441ID 1f442-1f443EB " +
        "1f444-1f445ID 1f446-1f450EB 1f451-1f465ID 1f466-1f478EB 1f479-1f47bID 1f47cEB 1f47d-1f480ID 1f481-1f483EB 1f484ID " +
        "1f485-1f487EB 1f488-1f48eID 1f48fEB 1f490ID 1f491EB 1f492-1f49fID 1f4a1ID 1f4a3ID 1f4a5-1f4a9ID " +
        "1f4aaEB 1f4ab-1f4aeID 1f4b0ID 1f4b3-1f4ffID 1f507-1f516ID 1f525-1f531ID 1f54a-1f573ID 1f574-1f575EB 1f576-1f579ID " +
        "1f57aEB 1f57b-1f58fID 1f590EB 1f591-1f594ID 1f595-1f596EB 1f597-1f5d3ID 1f5dc-1f5f3ID 1f5fa-1f644ID 1f645-1f647EB " +
        "1f648-1f64aID 1f64b-1f64fEB 1f676-1f678QU 1f679-1f67bNS 1f680-1f6a2ID 1f6a3EB 1f6a4-1f6b3ID 1f6b4-1f6b6EB 1f6b7-1f6bfID " +
        "1f6c0EB 1f6c1-1f6cbID 1f6ccEB 1f6cd-1f6ffID 1f774-1f776ID 1f77b-1f77fID 1f7d5-1f7ffID 1f90cEB 1f90d-1f90eID " +
        "1f90fEB 1f910-1f917ID 1f918-1f91fEB 1f920-1f925ID 1f926EB 1f927-1f92fID 1f930-1f939EB 1f93a-1f93bID 1f93c-1f93eEB " +
        "1f93f-1f976ID 1f977EB 1f978-1f9b4ID 1f9b5-1f9b6EB 1f9b7ID 1f9b8-1f9b9EB 1f9baID 1f9bbEB 1f9bc-1f9ccID " +
        "1f9cd-1f9cfEB 1f9d0ID 1f9d1-1f9ddEB 1f9de-1f9ffID 1fa58-1fac2ID 1fac3-1fac5EB 1fac6-1faefID 1faf0-1faf8EB 1faf9-1faffID " +
        "1fbf0-1fbf9NU 1fc00-1fffdID 20000-2fffdID 30000-3fffdID e0001CM e0020-e007fCM e0100-e01efCM "
    ).trim().split(" ").map(parseRange);

    var RIGHT_TO_LEFT = (
        "5beR 5c0R 5c3R 5c6R 5d0-5eaR 5ef-5f4R 608R 60bR 60dR " +
        "61b-64aR 66d-66fR 671-6d5R 6e5-6e6R 6ee-6efR 6fa-70dR 70f-710R 712-72fR 74d-7a5R " +
        "7b1R 7c0-7eaR 7f4-7f5R 7faR 7fe-815R 81aR 824R 828R 830-83eR " +
        "840-858R 85eR 860-86aR 870-88fR 8a0-8c9R 200fR fb1dR fb1f-fb28R fb2a-fb36R " +
        "fb38-fb3cR fb3eR fb40-fb41R fb43-fb44R fb46-fbc2R fbd3-fd3dR fd50-fd8fR fd92-fdc7R fdf0-fdfcR " +
        "fe70-fe74R fe76-fefcR 10800-10805R 10808R 1080a-10835R 10837-10838R 1083cR 1083f-10855R 10857-1089eR " +
        "108a7-108afR 108e0-108f2R 108f4-108f5R 108fb-1091bR 10920-10939R 1093f-10959R 10980-109b7R 109bc-109cfR 109d2-10a00R " +
        "10a10-10a13R 10a15-10a17R 10a19-10a35R 10a40-10a48R 10a50-10a58R 10a60-10a9fR 10ac0-10ae4R 10aeb-10af6R 10b00-10b35R " +
        "10b40-10b55R 10b58-10b72R 10b78-10b91R 10b99-10b9cR 10ba9-10bafR 10c00-10c48R 10c80-10cb2R 10cc0-10cf2R 10cfa-10d23R " +
        "10d4a-10d65R 10d6f-10d85R 10d8e-10d8fR 10e80-10ea9R 10eadR 10eb0-10eb1R 10ec2-10ec7R 10f00-10f27R 10f30-10f45R " +
        "10f51-10f59R 10f70-10f81R 10f86-10f89R 10fb0-10fcbR 10fe0-10ff6R 1e800-1e8c4R 1e8c7-1e8cfR 1e900-1e943R 1e94bR " +
        "1e950-1e959R 1e95e-1e95fR 1ec71-1ecb4R 1ed01-1ed3dR 1ee00-1ee03R 1ee05-1ee1fR 1ee21-1ee22R 1ee24R 1ee27R " +
        "1ee29-1ee32R 1ee34-1ee37R 1ee39R 1ee3bR 1ee42R 1ee47R 1ee49R 1ee4bR 1ee4d-1ee4fR " +
        "1ee51-1ee52R 1ee54R 1ee57R 1ee59R 1ee5bR 1ee5dR 1ee5fR 1ee61-1ee62R 1ee64R " +
        "1ee67-1ee6aR 1ee6c-1ee72R 1ee74-1ee77R 1ee79-1ee7cR 1ee7eR 1ee80-1ee89R 1ee8b-1ee9bR 1eea1-1eea3R 1eea5-1eea9R " +
        "1eeab-1eebbR "
    ).trim().split(" ").map(parseRange);


    function unicodeClass(ranges, cp, fallback) {
        var lo = 0;
        var hi = ranges.length;
        while (lo < hi) {
            var mid = (lo + hi) >>> 1;
            var range = ranges[mid];
            if (cp < range[0]) { hi = mid; }
            else if (cp > range[1]) { lo = mid + 1; }
            else { return range[2]; }
        }
        return fallback;
    }

    function rtlText(text) {
        // Ignore argument codes. The runs remaining after escape processing
        // go to canvas in logical order, including any embedded LTR numbers.
        if (typeof text !== "string") { return false; }
        for (var i = 0; i < text.length;) {
            var cp = text.codePointAt(i);
            if (unicodeClass(RIGHT_TO_LEFT, cp, "") === "R") { return true; }
            i += cp > 0xffff ? 2 : 1;
        }
        return false;
    }

    // UAX #14 classes with a space-delimited Hangul tailoring and a
    // dictionary-free SA fallback. Preserve whole Latin words and numbers.
    function mayBreak(left, right, earlier) {
        if (right === "SP" || right === "ZW" || right === "CM" ||
            right === "ZWJ" || left === "ZWJ" ||
            left === "WJ" || right === "WJ" ||
            left === "GL" || right === "GL" ||
            /^(CL|CP|EX|IS|SY|NS|IN|BA|HY)$/.test(right) ||
            left === "OP" || (left === "SP" && earlier === "OP") ||
            left === "QU" || right === "QU" || left === "BB" ||
            (left === "B2" && right === "B2")) {
            return false;
        }
        if (left === "SP" || left === "ZW" || left === "HY" || left === "BA") {
            return true;
        }
        if ((left === "IS" || left === "SY" || left === "PR") && right === "NU" ||
            left === "NU" && (right === "PO" || right === "PR") ||
            left === "EB" && right === "EM" || left === "RI" && right === "RI") {
            return false;
        }
        return /^(ID|SA|EB|EM|CB)$/.test(left) || /^(ID|SA|EB|EM|CB)$/.test(right);
    }

    // Keep escape sequences indivisible. Stock font changes and icons affect
    // width; unsupported plugin controls keep their original line layout.
    function wrapLine(bitmap, measureWidth, line, width, initialSize, plain, splitWord) {
        var tokens = [];
        var size = initialSize;
        var iconWidth = typeof ImageManager !== "undefined" &&
            ImageManager.iconWidth || Window_Base._iconWidth || 32;
        var pos;
        for (pos = 0; pos < line.length;) {
            var cp = line.codePointAt(pos);
            if (!plain && cp === 27) {
                var code = /^\x1b([A-Z]+|[$.|^!><{}\\])(?:\[(\d+)\])?/i.exec(line.slice(pos));
                if (!code || !/^(?:C|I|FS|PX|PY|[{}$.|^!><])$/i.test(code[1]) ||
                    /^(?:PX|PY)$/i.test(code[1]) ||
                    /^FS$/i.test(code[1]) && (!code[2] || !IS_MZ)) {
                    return { text: line, size: size };
                }
                var name = code[1].toUpperCase();
                var box = name === "I" ? iconWidth + 4 : 0;
                if (name === "{" && size <= 96) { size += 12; }
                if (name === "}" && size >= 24) { size -= 12; }
                if (name === "FS") { size = Number(code[2]); }
                tokens.push({ text: code[0], lb: box ? "ID" : "", box: box, size: size });
                pos += code[0].length;
            } else {
                var end = pos + (cp > 0xffff ? 2 : 1);
                var lb = unicodeClass(LINE_BREAK, cp, "AL");
                var last = tokens[tokens.length - 1];
                // Combining marks belong to the base even on NW.js builds
                // that predate Intl.Segmenter. Keep zero-width joiner sequences
                // and emoji modifiers together as well.
                if (last && last.lb && !last.box &&
                    (lb === "CM" || lb === "ZWJ" || last.join ||
                     last.lb === "EB" && lb === "EM")) {
                    last.text += line.slice(pos, end);
                    last.join = lb === "ZWJ";
                } else {
                    tokens.push({ text: line.slice(pos, end), lb: lb, box: 0, size: size });
                }
                pos = end;
            }
        }

        var points = [];
        var previous = "";
        var earlier = "";
        var pending = 0;
        for (var t = 0; t < tokens.length; t++) {
            var current = tokens[t].lb;
            if (!current) { continue; }
            // Emergency label wrapping permits a break inside an alphabetic
            // run. Combining marks remain in their token and numbers and
            // punctuation retain the ordinary Unicode break rules.
            var withinWord = splitWord && /^(AL|HL)$/.test(previous) && /^(AL|HL)$/.test(current);
            if (previous && (mayBreak(previous, current, earlier) || withinWord)) { points.push(pending); }
            if (previous !== "SP") { earlier = previous; }
            previous = current;
            pending = t + 1;
        }
        points.push(tokens.length);
        var lastBreak = 0;
        var output = [];
        var used = 0;
        var segmentStart = 0;
        var savedSize = bitmap.fontSize;
        try {
            for (var p = 0; p < points.length; p++) {
                var point = points[p];
                var seg = "";
                var segmentWidth = 0;
                for (var j = segmentStart; j < point; j++) {
                    var token = tokens[j];
                    if (!token.lb || token.box || bitmap.fontSize !== token.size) {
                        if (seg) { segmentWidth += measureWidth(seg); seg = ""; }
                        bitmap.fontSize = token.size;
                        segmentWidth += token.box;
                    }
                    if (token.lb && !token.box) { seg += token.text; }
                }
                var trailing = 0;
                if (seg) {
                    segmentWidth += measureWidth(seg);
                    var spaces = / +$/.exec(seg);
                    if (spaces) { trailing = measureWidth(spaces[0]); }
                }
                if (used + segmentWidth - trailing > width && segmentStart > lastBreak) {
                    output.push(tokens.slice(lastBreak, segmentStart).map(tokenText).join("").replace(/ +$/, ""));
                    lastBreak = segmentStart;
                    used = 0;
                }
                used += segmentWidth;
                segmentStart = point;
            }
        } finally {
            bitmap.fontSize = savedSize;
        }
        output.push(tokens.slice(lastBreak).map(tokenText).join(""));
        return { text: output.join("\n"), size: size };
    }

    function tokenText(token) { return token.text; }

    function wrapDisplay(win, text, width, size) {
        if (width <= 0 || size <= 0 || !text) { return text; }
        return text.split(/([\n\f])/).map(function(line) {
            if (line === "\f") { size = standardFontSizeOf(win); }
            if (line === "\n" || line === "\f") { return line; }
            var wrapped = wrapLine(win.contents, win.textWidth.bind(win), line, width, size, false);
            size = wrapped.size;
            return wrapped.text;
        }).join("");
    }

    function installFallbackFont(font) {
        if (typeof font !== "string" || !/^RPGMrt(?:Latin|CJK|Thai|Arabic|Hebrew)\.ttf$/.test(font)) return;
        var fallback = "RPGMrtFallback";
        var finished = false;
        function unavailable() {
            if (finished) return;
            finished = true;
            console.warn(PLUGIN_NAME + ": optional fallback font unavailable");
        }
        if (typeof FontFace !== "function" || typeof XMLHttpRequest !== "function" ||
            typeof document === "undefined" || !document.fonts || !Bitmap.prototype._makeFontNameText) {
            unavailable();
            return;
        }

        // MV and MZ both load local game data with XHR. Pass bytes to
        // FontFace so old NW.js does not resolve a CSS URL from script code.
        // Only register a loaded face, so optional font failures never
        // generate a FontFaceSet loadingerror or block the engine loader.
        var deadline = Date.now() + 5000;
        function loaded(face) {
            if (finished) return;
            document.fonts.add(face);
            var makeFont = Bitmap.prototype._makeFontNameText;
            Bitmap.prototype._makeFontNameText = function() {
                var original = makeFont.apply(this, arguments);
                var generic = /(\d+(?:\.\d+)?px\s+|,\s*)(sans-serif|serif|monospace|system-ui)(?=\s*,|\s*$)/i;
                return generic.test(original) ?
                    original.replace(generic, "$1" + fallback + ", $2") :
                    original + ", " + fallback;
            };
            finished = true;
            window.dispatchEvent(new Event("rpgmrt-fallback-font-loaded"));
        }

        try {
            var request = new XMLHttpRequest();
            request.open("GET", "js/plugins/rpgmrt-fonts/" + font);
            request.responseType = "arraybuffer";
            request.timeout = 15000;
            request.onload = function() {
                if (finished) return;
                if ((request.status !== 0 && request.status !== 200) || !request.response || !request.response.byteLength) {
                    unavailable();
                    return;
                }
                try {
                    new FontFace(fallback, request.response).load().then(loaded).catch(unavailable);
                } catch (_) {
                    unavailable();
                }
            };
            request.onerror = request.ontimeout = unavailable;
            request.send();
            if (typeof Scene_Boot !== "undefined" && Scene_Boot.prototype.isReady) {
                var bootReady = Scene_Boot.prototype.isReady;
                Scene_Boot.prototype.isReady = function() {
                    return bootReady.apply(this, arguments) && (finished || Date.now() >= deadline);
                };
            }
        } catch (_) {
            unavailable();
        }
    }

    installFallbackFont(raw.font);

    // Scope the substitute converter to the one renderer invocation.
    // Preserve third-party conversion aliases and restore the instance's
    // original property, even if a plugin throws during a draw.
    function drawWithConversion(win, scope, draw, args) {
        var previous = activeConversion;
        var old = Object.getOwnPropertyDescriptor(win, "convertEscapeCharacters");
        var convert = win.convertEscapeCharacters;
        if (!convert || old && !old.configurable) { return draw.apply(win, args); }
        Object.defineProperty(win, "convertEscapeCharacters", {
            configurable: true,
            value: function(text) {
                if (this === win && !scope.used &&
                    (scope.source === null || scope.source === text)) {
                    scope.used = true;
                    if (scope.prepared !== null) { return scope.prepared; }
                    var rows = scope.message && scope.message._texts;
                    if (richLive && Array.isArray(rows) && text === rows.join("\n")) {
                        // Use the authored 401 keys at the conversion boundary.
                        // A startMessage alias can also read allText for its own backlog.
                        var display = rows.map(substituteRaw);
                        if (display.some(function(row, i) { return row !== rows[i]; })) {
                            scope.rawMessageLines = [];
                            display.forEach(function(row, i) {
                                row.split("\n").forEach(function() {
                                    scope.rawMessageLines.push(row !== rows[i]);
                                });
                            });
                            arguments[0] = display.join("\n");
                        }
                    }
                    var converted = convert.apply(this, arguments);
                    if (!scope.rawMessageLines) { return substituteRich(converted); }
                    var lines = converted.split("\n");
                    // A resolved value or plugin can change the line count.
                    // Keep that result intact when the lines no longer align.
                    if (lines.length !== scope.rawMessageLines.length) { return converted; }
                    return lines.map(function(line, i) {
                        return scope.rawMessageLines[i] ? line : substituteRich(line);
                    }).join("\n");
                }
                return convert.apply(this, arguments);
            }
        });
        var domBefore = (scope.liveRich || scope.message && richLive) && beginRichDomDraw();
        activeConversion = scope;
        displayContext.depth++;
        try { return draw.apply(win, args); }
        finally {
            displayContext.depth--;
            activeConversion = previous;
            finishRichDomDraw(domBefore, scope.liveRich || scope.rawMessageLines);
            if (old) { Object.defineProperty(win, "convertEscapeCharacters", old); }
            else { delete win.convertEscapeCharacters; }
        }
    }

    // ------------------------------------------------------------------
    // Helpers
    // ------------------------------------------------------------------
    function windowClassOf(win) {
        try {
            return (win && win.constructor && win.constructor.name) || "";
        } catch (e) { return ""; }
    }
    function isExcluded(win) {
        if (!CFG.excluded.length) { return false; }
        var name = windowClassOf(win);
        for (var i = 0; i < CFG.excluded.length; i++) {
            if (CFG.excluded[i] === name) { return true; }
        }
        return false;
    }
    function cellWidthOf(win) {
        try {
            var o = CELLS[windowClassOf(win)];
            if (!o) { return 0; }
            // A margin at least as wide as the cell is a misconfiguration;
            // cap to the full cell instead of to nothing.
            return (o.m > 0 && o.m < o.w) ? o.w - o.m : o.w;
        } catch (e) { return 0; }
    }
    // Runtime cell learning. A widthless drawTextEx run never learns the bar
    // or column it was authored inside, but the game gives it away a moment
    // later: the companion value it right-aligns in the same row is drawn
    // into the box [x, x + maxWidth], whose right edge IS the cell's right
    // edge — the same arithmetic Hook A repairs when that width goes
    // negative. Edges are recorded per layout and per row, and a
    // widthless run is capped to the nearest edge to the right of where it
    // starts. A configured cell (CELLS) always wins: a row that draws no
    // companion value is the one case a person still has to pin by hand.
    var ROWS = Object.create(null);
    var windowRows = new WeakMap();
    var bitmapWindows = new WeakMap();
    var gaugeLabels = new WeakSet();
    var ROW_LIMIT = 48;
    var ROW_TOLERANCE = 8;

    function contentsRight(bitmap) {
        var owner = bitmapWindows.get(bitmap);
        if (owner && (!owner.origin || owner.origin.x === 0) && owner.innerWidth > 0 &&
            !(typeof owner.maxScrollX === "function" && owner.maxScrollX() > 0)) {
            return Math.min(bitmap.width, owner.innerWidth);
        }
        return bitmap.width;
    }

    // The part of a window's contents the player sees. A plugin can make
    // the bitmap larger than the inner area (NRP_MessageWindow resizes the
    // message contents to the whole window); the frame clips the rest.
    function visibleWidth(win) {
        var width = win.contents.width;
        if (win.innerWidth > 0 && (!win.origin || win.origin.x === 0)) {
            width = Math.min(width, win.innerWidth);
        }
        return width;
    }
    function visibleHeight(win) {
        var height = win.contents.height;
        if (win.innerHeight > 0 && (!win.origin || win.origin.y === 0)) {
            height = Math.min(height, win.innerHeight);
        }
        return height;
    }

    function cellLayout(win) {
        return windowClassOf(win) + ":" + win.contents.width + ":" + win.contents.height;
    }

    if (Window_Base.prototype.createContents) {
        var createContents = Window_Base.prototype.createContents;
        Window_Base.prototype.createContents = function() {
            var result = createContents.apply(this, arguments);
            if (this.contents) { bitmapWindows.set(this.contents, this); }
            return result;
        };
    }

    if (IS_MZ && CFG.enabled && CFG.fitSingle &&
        typeof Sprite_Gauge === "function" && Sprite_Gauge.prototype.drawLabel) {
        var createGaugeBitmap = Sprite_Gauge.prototype.createBitmap;
        if (createGaugeBitmap) Sprite_Gauge.prototype.createBitmap = function() {
            var result = createGaugeBitmap.apply(this, arguments);
            if (this.bitmap) gaugeLabels.add(this.bitmap);
            return result;
        };
        var drawGaugeLabel = Sprite_Gauge.prototype.drawLabel;
        Sprite_Gauge.prototype.drawLabel = function() {
            // Stock MZ draws labels on a separate bitmap, starting at half
            // the outline width but passing the whole bitmap width.
            if (this.bitmap) { gaugeLabels.add(this.bitmap); }
            return drawGaugeLabel.apply(this, arguments);
        };
    }

    function rememberCell(rows, y, right, left) {
        for (var i = 0; i < rows.length; i++) {
            if (Math.abs(rows[i].y - y) <= 2 && Math.abs(rows[i].right - right) <= 2) {
                rows[i].valueLeft = left;
                return;
            }
        }
        if (rows.length < ROW_LIMIT) rows.push({ y: y, right: right, valueLeft: left });
    }

    function noteCellEdge(win, y, right, companionLines, available) {
        try {
            var contents = win.contents;
            if (!contents || !isFinite(right) || right <= 0 ||
                right > contents.width) { return; }
            // The right edge comes from the caller's box; reserve the
            // visible digits or value within that box before placing a label.
            var advance = widestLine(contents, companionLines);
            if (available > 0) { advance = Math.min(advance, available); }
            if (!isFinite(advance) || advance <= 0) { return; }
            var observer = overflowMonitor();
            if (observer) { observer.recordCompanion(contents, y, right, right - advance); }
            var key = cellLayout(win);
            var layout = windowRows.get(win);
            if (!layout || layout.key !== key) {
                layout = { key: key, rows: [] };
                windowRows.set(win, layout);
            }
            rememberCell(layout.rows, y, right, right - advance);
            rememberCell(ROWS[key] || (ROWS[key] = []), y, right, right - advance);
        } catch (e) { /* the draw itself is what matters */ }
    }

    function nearestCell(rows, x, y, min) {
        if (!rows) { return null; }
        // A row's companion sits ON the row: engines draw label and value at
        // the same y, or a few pixels apart for baseline, while consecutive
        // rows are a full line pitch apart (MV's own status layout uses 36 px
        // for 26 px text). An 8 px tolerance therefore reaches the companion
        // and cannot reach the row above or below - which is what keeps a
        // widthless draw that has no companion (stock drawProfile) uncapped.
        var best = null;
        for (var i = 0; i < rows.length; i++) {
            if (Math.abs(rows[i].y - y) > ROW_TOLERANCE) { continue; }
            var w = rows[i].right - x;
            // Narrower than two glyphs is not a cell, it is unrelated
            // right-aligned text crossing this row. Never shrink for that.
            if (w < min) { continue; }
            if (!best || rows[i].right < best.right) { best = rows[i]; }
        }
        return best;
    }

    function learnedCellOf(win, x, y, std) {
        var key = cellLayout(win);
        var layout = windowRows.get(win);
        var min = (std > 0 ? std : 26) * 2;
        return nearestCell(layout && layout.key === key && layout.rows, x, y, min) ||
            nearestCell(ROWS[key], x, y, min);
    }

    function standardFontSizeOf(win) {
        try {
            if (win && typeof win.standardFontSize === "function") {
                return win.standardFontSize();
            }
            if (window.$gameSystem &&
                typeof $gameSystem.mainFontSize === "function") {
                return $gameSystem.mainFontSize();
            }
        } catch (e) { /* fall through */ }
        return (win && win.contents) ? win.contents.fontSize : 26;
    }
    // \f page breaks split text into independently paged boxes: measure
    // each page on its own so width/height are per-page, not cumulative.
    // Handles all three encodings: literal form-feed, ESC+"f" (converted)
    // and backslash+"f" (raw).
    function splitPages(text) {
        var t = text.replace(/\u001bf/g, "\f").replace(/\\f/g, "\f");
        return t.split("\f");
    }

    // ------------------------------------------------------------------
    // Measurement
    // ------------------------------------------------------------------
    // MV and MZ declare Window.contents as an accessor that stores the bitmap
    // on the window's own contents sprite. Assigning through a shadow would
    // run that setter on the real window's sprite and leave the measuring
    // proxy (and its _ttfSkip) as the real window's bitmap. Shadow it with an
    // own data property instead.
    function shadowContents(shadow, bitmap) {
        Object.defineProperty(shadow, "contents", {
            value: bitmap, writable: true, configurable: true, enumerable: true
        });
        return bitmap;
    }

    // MZ: dry-run the engine's own renderer on a sandboxed copy of the
    // window. Object.create keeps every mutation on the shadow, the bitmap
    // proxy isolates font/colour changes (and stubs clear()), drawing is
    // switched off (ts.drawing = false so flushTextState never paints), and
    // the stock pause/money side effects are stubbed. This is correct no
    // matter whether the game wraps: MZ's run-width comes from the
    // maxWidth hint, MV-style plugins that wrap on real words are measured
    // exactly as they will draw.
    function measureMZ(win, text, availW, preconverted, x, y) {
        var shadow = Object.create(win);
        var cproxy = Object.create(win.contents);
        cproxy._ttfSkip = true;
        shadowContents(shadow, cproxy);
        shadow._ttfScale = null;
        shadow.startPause = noop;
        shadow.startWait = noop;
        shadow._goldWindow = { open: noop };
        var width = 0;
        var height = 0;
        var pages = splitPages(text);
        for (var i = 0; i < pages.length; i++) {
            cproxy.fontSize = win.contents.fontSize;
            var ts = shadow.createTextState(
                preconverted ? "" : pages[i], x, y, availW);
            if (preconverted) {
                ts.text = pages[i];
                if (rtlTarget || rtlText(ts.text)) {
                    ts.rtl = true;
                    ts.x = ts.startX = x + availW;
                    ts.buffer = shadow.createTextBuffer(true);
                }
                ts.height = shadow.calcTextHeight(ts);
            }
            ts.drawing = false;
            shadow.processAllText(ts);
            if (ts.outputWidth > width) { width = ts.outputWidth; }
            if (ts.outputHeight > height) { height = ts.outputHeight; }
        }
        return { width: width, height: height };
    }

    // MV 1.6.2 paints each glyph separately. Measure the same advances and
    // call calcTextHeight with the starting font of each line, without
    // invoking escape handlers that may change game state.
    var MV_TOKENS = /\u001b(?:[CI]\[\d+\]|[\$.|\^!><{}\\]|[A-Za-z]+)|[^\u001b]/gi;
    function measureMV(win, text, availW, preconverted) {
        var converted = preconverted ? text :
            ((typeof win.convertEscapeCharacters === "function") ?
             win.convertEscapeCharacters(text) : text);
        var shadow = Object.create(win);
        shadowContents(shadow, Object.create(win.contents));
        var base = win.contents.fontSize;
        var width = 0;
        var height = 0;
        var pages = splitPages(converted);
        for (var p = 0; p < pages.length; p++) {
            var lines = pages[p].split("\n");
            var pageH = 0;
            shadow.contents.fontSize = base;
            for (var i = 0; i < lines.length; i++) {
                var line = lines[i];
                pageH += typeof shadow.calcTextHeight === "function" ?
                    shadow.calcTextHeight({ text: line, index: 0 }, false) :
                    typeof shadow.lineHeight === "function" ? shadow.lineHeight() : 36;
                var advance = 0;
                var tokens = line.match(MV_TOKENS) || [];
                for (var j = 0; j < tokens.length; j++) {
                    var token = tokens[j];
                    if (token === "\u001b{" && shadow.contents.fontSize <= 96) {
                        shadow.contents.fontSize += 12;
                    } else if (token === "\u001b}" && shadow.contents.fontSize >= 24) {
                        shadow.contents.fontSize -= 12;
                    } else if (/^\u001bi\[\d+\]$/i.test(token)) {
                        advance += (Window_Base._iconWidth ||
                            typeof ImageManager !== "undefined" && ImageManager.iconWidth || 32) + 4;
                    } else if (token.charCodeAt(0) >= 32) {
                        advance += shadow.textWidth(token);
                    }
                }
                if (advance > width) { width = advance; }
            }
            if (pageH > height) { height = pageH; }
        }
        return { width: width, height: height };
    }
    function measureText(win, text, availW, preconverted, x, y) {
        if (IS_MZ) { return measureMZ(win, text, availW, preconverted, x, y); }
        return measureMV(win, text, availW, preconverted);
    }

    function boxScale(measured, width, height) {
        var scale = measured.width > width ? width / measured.width : 1;
        return height > 0 && measured.height > height ? Math.min(scale, height / measured.height) : scale;
    }

    // MZ's \FS[n] sets an absolute size, so shrinking the window's font
    // leaves that text as wide as before. A message page that sets its own
    // size scales its codes with the page, one measured step at a time,
    // down to the same floor.
    var FONT_CODE = /\x1bFS\[(\d+)\]/gi;
    function shrinkFontCodes(text, scale) {
        return text.replace(FONT_CODE, function(code, n) {
            var size = Number(n);
            if (size <= MIN_FONT) { return code; }
            return "\x1bFS[" + Math.max(MIN_FONT, Math.min(size - 1, Math.floor(size * scale))) + "]";
        });
    }
    function fontCodesAboveFloor(text) {
        var above = false;
        text.replace(FONT_CODE, function(code, n) {
            if (Number(n) > MIN_FONT) { above = true; }
            return code;
        });
        return above;
    }

    function shrinkRich(win, text, width, height, x, y, size, scaleCodes) {
        var measured = measureText(win, text, width, true, x, y);
        var scale = boxScale(measured, width, height);
        var codes = Boolean(scaleCodes) && IS_MZ && hasOnlyStockEscapes(text) &&
            fontCodesAboveFloor(text);
        while (scale < 1 && (size > MIN_FONT || codes && fontCodesAboveFloor(text))) {
            size = Math.max(MIN_FONT, Math.min(size - 1, Math.floor(size * scale)));
            if (codes) { text = shrinkFontCodes(text, scale); }
            // Unknown escape handlers can have side effects in the engine's
            // measuring pass. Keep the first estimate for those blocks.
            if (!hasOnlyStockEscapes(text)) return { size: size, measured: null };
            win.contents.fontSize = size;
            measured = measureText(win, text, width, true, x, y);
            scale = boxScale(measured, width, height);
        }
        return { size: size, measured: measured, text: text };
    }

    function hasOnlyStockEscapes(text) {
        return !/\x1b/.test(text.replace(/\x1b(?:(?:C|I|PX|PY|FS)\[\d+\]|[{}$.|^!><])/gi, ""));
    }

    // ------------------------------------------------------------------
    // Re-entry guards (recursion-crash class fix — keeps ANY game running).
    //
    // This plugin installs LAST, so its wrappers sit on top of every other
    // drawText/drawTextEx alias. While we call the aliased original, the
    // engine or another plugin can call Bitmap.prototype.drawText again:
    //   * MV >= 1.9's small-text pass — drawText diverts to drawSmallText
    //     whenever fontSize < Bitmap.minFontSize (21), and drawSmallText
    //     re-enters drawText on a shared helper bitmap. Because the engine
    //     scales maxWidth by minFontSize / fontSize, the re-entrant
    //     overflow check is mathematically IDENTICAL to the one that just
    //     fired, so an unguarded shrink-to-fit recurses until the stack
    //     overflows ("Maximum call stack size exceeded" — observed on a
    //     game where this plugin shrank a window font below the engine
    //     threshold while TestCoreEngine aliased drawText between us and
    //     the engine).
    //   * outline/shadow plugins that redraw the same text by calling
    //     drawText again, and any future engine that adds its own re-entry,
    //     produce the same unbounded alias loop.
    //
    // The guards below make any re-entrant call fall straight through to
    // the aliased chain — which includes the engine's own (correct) small
    // text handling — so the fit logic runs at most once per outermost
    // draw and recursion is structurally impossible regardless of engine
    // version or plugin stack. Nested draws from unrelated bitmaps during
    // one fit pass skip auto-fit; they always did belong to the outer
    // draw's own bookkeeping.
    // ------------------------------------------------------------------
    var inBitmapFit = false;
    var inTextExMeasure = false;
    var inRichDraw = false;
    var richPaint = null;

    function clipText(context, x, width, height, y) {
        if (!context || !context.save || !context.restore || !context.clip ||
            typeof Path2D !== "function") return false;
        var boundary = new Path2D();
        boundary.rect(x, y || 0, width, height);
        context.save();
        context.clip(boundary);
        return true;
    }

    function richPaintFor(bitmap, text, x, width, measuredWidth, size, rtl) {
        if (!(measuredWidth > width)) return null;
        var prose = text.replace(/\x1bC\[\d+\]/gi, "");
        // Keep icons and authored cursor or style changes at native scale.
        var ratio = /\x1b/.test(prose) ? 1 : Math.max(width / measuredWidth, squeezeFloor(prose, size));
        return {
            bitmap: bitmap, ratio: ratio, left: rtl ? x + width : x,
            clipX: x, clipWidth: width, width: measuredWidth * ratio
        };
    }

    function plainWidth(bitmap, text) {
        // MV 1.6.2 and MZ 1.3.3 Bitmap.drawText set the canvas font from
        // _makeFontNameText. A plugin can cache a different measureTextWidth
        // value, so prefer the metric from the font that reaches the canvas.
        return plainInk(bitmap, bitmap._context || bitmap.context, text).width;
    }

    function widestLine(bitmap, lines) {
        var width = 0;
        for (var i = 0; i < lines.length; i++) {
            var measured = plainWidth(bitmap, lines[i]);
            if (measured > width) width = measured;
        }
        return width;
    }

    function shrinkPlain(bitmap, lines, width, floor, measured) {
        while (bitmap.fontSize > floor && measured > width) {
            var size = bitmap.fontSize;
            bitmap.fontSize = Math.max(floor, Math.min(size - 1, Math.floor(size * width / measured)));
            measured = widestLine(bitmap, lines);
        }
        return measured;
    }

    function wrapPlain(bitmap, text, x, y, width, lineHeight, splitWord) {
        if (/[\x00-\x1f]/.test(text) || !(x >= 0 && y >= 0 && y + lineHeight <= bitmap.height &&
            lineHeight >= 2 * (bitmap.fontSize + 2))) return null;
        var measure = plainWidth.bind(null, bitmap);
        var wrapped = wrapLine(bitmap, measure, text, width, bitmap.fontSize, true, splitWord).text.split("\n");
        return wrapped.length === 2 && wrapped.every(function(line) { return measure(line) <= width; }) ?
            wrapped : null;
    }

    // ------------------------------------------------------------------
    // Hook A: Bitmap.drawText — standalone draws with a caller or contents
    // bound. Rich text keeps its own layout, including MV's per-glyph draws.
    // ------------------------------------------------------------------
    if (Bitmap.prototype.drawText) {
        rpgmrtDrawTextHooks(Bitmap).use(function(_bitmapDrawText) {
            return function(text, x, y, maxWidth, lineHeight, align) {
                if (inBitmapFit) {
                    // Re-entry (engine small-text helper, plugin redraw, ...):
                    // draw straight through; the outer call owns the fit.
                    return _bitmapDrawText.apply(this, arguments);
                }
                if (!displayDepth && !inTextExMeasure) {
                    var rawText = text;
                    text = substitute(text);
                    if (arguments.length) { arguments[0] = text; }
                    if (!bitmapWindows.get(this)) { noteLooseDraw(null, rawText, text); }
                }
                var context = this._context || this.context;
                var directed = context && "direction" in context && rtlText(text);
                var previousDirection = directed ? context.direction : null;
                if (directed) { context.direction = "rtl"; }
                var baseSize = this.fontSize;
                var owner = bitmapWindows.get(this);
                var restoreFont = false;
                var clipped = false;
                inBitmapFit = true;
                var canFit = CFG.enabled && CFG.fitSingle && !this._ttfSkip && !inRichDraw && !inTextExMeasure;
                // Engine landmine (any caller can step on it; we shipped one
                // ourselves in v1.0.5): engines with the small-text pass draw
                // fonts below Bitmap.minFontSize through ONE shared static
                // helper bitmap, resized on demand to maxWidth scaled by
                // minFontSize / fontSize. An effectively unbounded maxWidth
                // (0xffffff) blows the helper up to megapixels (measured
                // live: 1632 -> 26,738,688 px wide); a canvas that large
                // silently paints NOTHING, and from then on EVERY small-font
                // text anywhere in the game blts blank until reload. Keep the
                // request inside a valid helper (scaled by minFontSize /
                // fontSize so even a 1px font cannot ask for >16384 scaled);
                // legitimate draws are far below that ceiling.
                if (CFG.enabled && typeof Bitmap.minFontSize === "number" &&
                    this.fontSize < Bitmap.minFontSize && this.fontSize > 0 &&
                    typeof maxWidth === "number" &&
                    maxWidth * Bitmap.minFontSize / this.fontSize > 16384) {
                    arguments[3] = 16384 * this.fontSize / Bitmap.minFontSize;
                }
                // Degenerate companion draws: the widespread "right-aligned
                // value after a label" idiom (this game's status bars, and the
                // stock engine's own drawCurrentAndMax) passes
                // maxWidth = cell - labelWidth. When translation grows the
                // label past the cell that goes negative: MV right-aligns at
                // x + maxWidth (the cell edge, correct but unmeasured), and
                // engine-aliased-style plugins clamp negatives to 0 - which MV turns into
                // 0xffffffff, drawing the text 4 billion px away, invisible.
                // Normalise to the caller's own arithmetic: right edge at
                // x + maxWidth, full size. Numbers must be accepted, not just
                // strings: eval'd values (79, not "79") are this idiom's
                // common case - verified live.
                // The width must stay BOUNDED (measured live): passing
                // 0xffffff here sent an unbounded maxWidth into the shared
                // small-text helper above and blanked every small font in
                // the game. Text width + 8 is the smallest honest bound and
                // keeps the fit pass a no-op (w <= maxWidth).
                if (CFG.enabled && CFG.fitSingle && !this._ttfSkip && align === "right" &&
                    typeof maxWidth === "number" && maxWidth < 0 &&
                    (typeof text === "number" ? isFinite(text)
                     : (typeof text === "string" && text.length > 0))) {
                    try {
                        var _tw = this.measureTextWidth(String(text));
                        if (_tw > 0 && isFinite(x + maxWidth)) {
                            arguments[1] = x + maxWidth - _tw;
                            arguments[3] = Math.ceil(_tw) + 8;
                            arguments[5] = "left";
                        }
                    } catch (e) { /* draw as the engine would */ }
                }
                try {
                    var split = null;
                    var limit = arguments[3];
                    var paintWidth;
                    var fitText = typeof text === "number" && isFinite(text) ? String(text) : text;
                    try {
                        if (canFit && (owner || gaugeLabels.has(this)) && !(maxWidth < 0)) {
                            var right = contentsRight(this);
                            var room = right - x;
                            if (x >= 0 && room > 0) {
                                if (limit > room || !limit && align !== "right" && align !== "center") {
                                    // MV 1.6.2 and MZ 1.3.3 use x + maxWidth as
                                    // the right anchor. Keep its box on the bitmap.
                                    limit = arguments[3] = room;
                                }
                                if (x + limit >= right && typeof text === "string" && text) {
                                    var ink = plainInk(this, context, text);
                                    var overhang = ink.actualBoundingBoxRight - ink.width;
                                    if (overhang > 0 && ink.width > 0) {
                                        limit = arguments[3] = Math.max(limit - overhang,
                                            limit * ink.width / ink.actualBoundingBoxRight);
                                    }
                                }
                            }
                        }
                        if (canFit && typeof fitText === "string" && fitText && limit > 0 && limit < 0xffffff) {
                            var lines = fitText.split("\n");
                            var fitted = widestLine(this, lines);
                            if (fitted > limit && owner) split = wrapPlain(this, fitText, x, y, limit, lineHeight);
                            if (fitted > limit && !split) {
                                fitted = shrinkPlain(this, lines, limit, MIN_FONT, fitted);
                                if (fitted > limit && owner) {
                                    split = wrapPlain(this, fitText, x, y, limit, lineHeight) ||
                                        wrapPlain(this, fitText, x, y, limit, lineHeight, true);
                                }
                            }
                            if (!split) {
                                var advance = lines.length === 1 ? fitted : plainWidth(this, fitText);
                                if (advance > limit) {
                                    paintWidth = Math.max(limit, advance * squeezeFloor(fitText, this.fontSize));
                                }
                            }
                            if (this.fontSize < baseSize) noteTfit(this.fontSize / baseSize, "bitmap", "", text);
                        }
                    } catch (e) { this.fontSize = baseSize; }
                    restoreFont = this.fontSize !== baseSize;
                    if (align === "right" && owner && !this._ttfSkip && !inTextExMeasure &&
                        !inRichDraw && typeof maxWidth === "number" && isFinite(x) && isFinite(y) &&
                        (typeof text === "string" || typeof text === "number")) {
                        noteCellEdge(owner, y, x + (maxWidth < 0 ? maxWidth : limit), split || [String(text)], limit);
                    }
                    if (split) {
                        var bitmap = this;
                        var drawLabel = function() {
                            _bitmapDrawText.call(bitmap, split[0], x, y, limit, lineHeight / 2, align);
                            return _bitmapDrawText.call(bitmap, split[1], x, y + lineHeight / 2,
                                limit, lineHeight / 2, align);
                        };
                        var observer = overflowMonitor();
                        return observer && observer.drawWrappedLabel ?
                            observer.drawWrappedLabel(bitmap, text, drawLabel) : drawLabel();
                    }
                    if (!inRichDraw && !inTextExMeasure && overflowMonitor() &&
                        typeof text === "string" && text.trim()) {
                        try {
                            var ink = plainInk(this, context, text);
                            var line = arguments[4];
                            // MV 1.6.2 and MZ 1.3.3 Bitmap.drawText use an
                            // alphabetic baseline at half a line plus 0.35em.
                            var baseline = arguments[2] + line / 2 + this.fontSize * 0.35;
                            if (IS_MZ) { baseline = Math.round(baseline); }
                            var ascent = isFinite(ink.actualBoundingBoxAscent) ?
                                ink.actualBoundingBoxAscent : this.fontSize * 0.75;
                            var descent = isFinite(ink.actualBoundingBoxDescent) ?
                                ink.actualBoundingBoxDescent : this.fontSize * 0.25;
                            measureDrawOverflow(this, text, arguments[1], baseline - ascent,
                                arguments[3] || 0, line, ink.width, ascent + descent, {
                                    plain: true, align: arguments[5], cellW: null,
                                    inkLeft: ink.actualBoundingBoxLeft, inkRight: ink.actualBoundingBoxRight,
                                    paintWidth: paintWidth, atLimits: paintWidth !== undefined,
                                    clipped: paintWidth > limit
                                });
                        } catch (e) { /* diagnostics cannot interfere with drawing */ }
                    }
                    if (paintWidth > limit) {
                        var extra = paintWidth - limit;
                        clipped = clipText(context, arguments[1], limit, this.height);
                        if (arguments[5] === "right") { arguments[1] -= extra; }
                        if (arguments[5] === "center") { arguments[1] -= extra / 2; }
                        arguments[3] = paintWidth;
                    }
                    if (richPaint && richPaint.bitmap === this && richPaint.ratio < 1 &&
                        typeof text === "string" && text && !inTextExMeasure) {
                        var richWidth = plainWidth(this, text);
                        if (richWidth > 0) {
                            arguments[1] = richPaint.left + (x - richPaint.left) * richPaint.ratio;
                            arguments[3] = richWidth * richPaint.ratio;
                        }
                    }
                    return _bitmapDrawText.apply(this, arguments);
                } finally {
                    inBitmapFit = false;
                    if (clipped) { context.restore(); }
                    if (directed) { context.direction = previousDirection; }
                    if (restoreFont) this.fontSize = baseSize;
                }
            };
        });
    }

    // Window-side draw tap, on the wrapper every window draw passes through
    // before reaching the bitmap. Associate replacement bitmaps with the
    // window too and tag exclusions for the duration of the plain draw.
    if (Window_Base.prototype.drawText) {
        var _windowDrawText = Window_Base.prototype.drawText;
        Window_Base.prototype.drawText = function(text, x, y, maxWidth, align) {
            var contents = this.contents;
            // Empty exclude list: no class-name lookup on the hot path.
            var ex = CFG.excluded.length ? isExcluded(this) : false;
            if (!displayDepth && !inTextExMeasure) {
                var raw = text;
                text = plainFor(this, text);
                arguments[0] = text;
                noteWindowDraw(this, false, raw, text);
            }
            if (contents) { bitmapWindows.set(contents, this); }
            if (rtlText(text) && (align === undefined || align === "left")) {
                arguments[4] = "right";
                arguments.length = Math.max(arguments.length, 5);
            }
            var prev = contents && contents._ttfSkip;
            if (contents && ex) { contents._ttfSkip = true; }
            displayDepth++;
            try { return _windowDrawText.apply(this, arguments); }
            finally {
                displayDepth--;
                if (contents && ex) { contents._ttfSkip = prev; }
            }
        };
    }

    // ------------------------------------------------------------------
    // Font plumbing: resetFontSettings is the single choke point every
    // window passes through before drawing. _ttfScale marks "currently
    // auto-fitting"; the wrapper rescales the standard font size once and
    // every later reset (new page, redraw, \f) stays scaled. The factor is
    // always <= 1, so we never grow fonts past what the game set.
    // ------------------------------------------------------------------
    if (Window_Base.prototype.resetFontSettings) {
        var _resetFontSettings = Window_Base.prototype.resetFontSettings;
        Window_Base.prototype.resetFontSettings = function() {
            _resetFontSettings.apply(this, arguments);
            if (this.contents && this._ttfScale > 0 && this._ttfScale < 1) {
                var fs = Math.floor(this.contents.fontSize * this._ttfScale);
                this.contents.fontSize = Math.min(this.contents.fontSize, Math.max(fs, MIN_FONT));
            }
        };
    }

    function convertedFor(win, text) {
        if (typeof Window_ChoiceList !== "undefined" && win instanceof Window_ChoiceList) {
            var raw = substituteRaw(text);
            if (raw !== text) {
                var display = win.convertEscapeCharacters ? win.convertEscapeCharacters(raw) : raw;
                return { original: display, display: display, liveRich: true };
            }
        }
        var converted = win.convertEscapeCharacters ? win.convertEscapeCharacters(text) : text;
        return { original: converted, display: substituteRich(converted) };
    }

    function installNameBoxFitting() {
        if (!CFG.enabled || !CFG.fitMulti || typeof Window_NameBox === "undefined") return;
        if (!IS_MZ && (typeof Imported === "undefined" || !Imported.YEP_MessageCore)) return;
        var prototype = Window_NameBox.prototype;
        var names = IS_MZ ?
            ["initialize", "setMessageWindow", "setName", "start", "updatePlacement",
                "windowWidth", "windowHeight", "refresh"] :
            ["initialize", "windowWidth", "windowHeight", "textWidthEx", "refresh",
                "adjustPositionX", "adjustPositionY"];
        var inherited = ["createContents", "fittingHeight", "move", "itemPadding", "baseTextRect", "textSizeEx"];
        function overridesLayoutMethod(win) {
            return inherited.some(function(name) {
                return Object.prototype.hasOwnProperty.call(win, name);
            });
        }
        if (overridesLayoutMethod(prototype)) return;
        var methods = names.map(function(name) { return prototype[name]; });
        if (methods.some(function(method) { return typeof method !== "function"; })) return;
        var bodies = methods.map(function(method) {
            return Function.prototype.toString.call(method).replace(/\s/g, "");
        }).join("|");
        var signature = 2166136261;
        for (var i = 0; i < bodies.length; i++) {
            signature = Math.imul(signature ^ bodies.charCodeAt(i), 16777619);
        }
        signature >>>= 0;
        // Stock MZ 1.0.0–1.10.0 samples share one implementation.
        // YEP_MessageCore 1.07/1.11 and 1.19 have separate implementations.
        if (IS_MZ ? signature !== 0x5ab34389 :
            signature !== 0x92fcf785 && signature !== 0xa081752e) return;

        var windowWidth = prototype.windowWidth;
        function fittedNameWidth() {
            var win = this;
            var parent = IS_MZ ? this._messageWindow : this._parentWindow;
            var text = IS_MZ ? this._name : this._text;
            if (!parent || !(parent.width > 0) || !this.contents || !text || isExcluded(this) ||
                Object.getPrototypeOf(this) !== prototype ||
                overridesLayoutMethod(this) || overridesLayoutMethod(prototype) ||
                names.some(function(name, index) {
                    return win[name] !== (name === "windowWidth" ? fittedNameWidth : methods[index]);
                })) return windowWidth.apply(this, arguments);

            var measuring = inTextExMeasure;
            inTextExMeasure = true;
            var width;
            try {
                // YEP measures by drawing offscreen; use its original font
                // and advance before checking the translated version.
                width = windowWidth.apply(this, arguments);
            } finally {
                inTextExMeasure = measuring;
            }
            var available = Math.min(parent.width, Graphics.boxWidth);
            if (width >= available) return available;

            var size = this.contents.fontSize;
            inTextExMeasure = true;
            try {
                var converted = convertedFor(this, text);
                if (converted.original === converted.display ||
                    !hasOnlyStockEscapes(converted.display)) return width;
                this.contents.fontSize = standardFontSizeOf(this);
                var original = measureText(this, converted.original, available, true, 0, 0).width;
                var translated = measureText(this, converted.display, available, true, 0, 0).width;
                return Math.max(width, Math.min(available, Math.ceil(width + translated - original)));
            } catch (e) {
                return width;
            } finally {
                this.contents.fontSize = size;
                inTextExMeasure = measuring;
            }
        }
        prototype.windowWidth = fittedNameWidth;
    }

    installNameBoxFitting();

    if (typeof Window_ChoiceList !== "undefined" && Window_ChoiceList.prototype.textSizeEx) {
        var choiceTextSize = Window_ChoiceList.prototype.textSizeEx;
        Window_ChoiceList.prototype.textSizeEx = function(text) {
            arguments[0] = substituteRaw(text);
            return choiceTextSize.apply(this, arguments);
        };
    }

    function widthOfUnchangedText(win, text, size) {
        // Backstop candidates contain no engine controls after conversion.
        // Keep drawTextEx's layout return tied to the original text.
        var saved = win.contents.fontSize;
        win.contents.fontSize = size || saved;
        try {
            var lines = text.split("\n");
            if (IS_MZ) {
                return lines.reduce(function(width, line) {
                    return Math.max(width, win.textWidth(line));
                }, 0);
            }
            return lines[lines.length - 1].split("").reduce(function(width, part) {
                return width + win.textWidth(part);
            }, 0);
        } finally {
            win.contents.fontSize = saved;
        }
    }

    // MZ supplies a run buffer and bidi positioning. Set the direction on
    // the disposable draw state, before Window_Message.newLineX uses it.
    if (IS_MZ) {
        var createTextState = Window_Base.prototype.createTextState;
        Window_Base.prototype.createTextState = function(text, x, y, width) {
            var state = createTextState.apply(this, arguments);
            var scope = activeConversion;
            if (scope && scope.win === this && scope.used &&
                (rtlTarget || rtlText(state.text))) {
                state.rtl = true;
                state.buffer = this.createTextBuffer(true);
                state.startX = state.x = x + (width > 0 ? width : 0);
            }
            return state;
        };
    } else if (Window_Base.prototype.processNormalCharacter) {
        var processNormal = Window_Base.prototype.processNormalCharacter;
        Window_Base.prototype.processNormalCharacter = function(state) {
            if (!state._ttfRtl && !(activeConversion &&
                activeConversion.win === this && activeConversion.right !== null)) {
                return processNormal.apply(this, arguments);
            }
            var run = /^[^\x00-\x1f]+/.exec(state.text.slice(state.index));
            if (!run) { return processNormal.apply(this, arguments); }
            var text = "\u202b" + run[0] + "\u202c";
            var width = this.textWidth(text);
            this.contents.drawText(text, state.x - width, state.y, width, state.height);
            state.index += run[0].length;
            state.x -= width;
        };
        var processCharacter = Window_Base.prototype.processCharacter;
        if (processCharacter) {
            Window_Base.prototype.processCharacter = function(state) {
                var scope = activeConversion;
                if (scope && scope.win === this && scope.right !== null && !state._ttfRtl) {
                    state._ttfRtl = true;
                    scope.mvState = state;
                    state.left = state.x = scope.right;
                }
                return processCharacter.apply(this, arguments);
            };
        }
    }

    if (Window_Base.prototype.processDrawIcon) {
        var processIcon = Window_Base.prototype.processDrawIcon;
        Window_Base.prototype.processDrawIcon = function(icon, state) {
            var rtl = state.rtl || state._ttfRtl;
            var width = (typeof ImageManager !== "undefined" && ImageManager.iconWidth ||
                         Window_Base._iconWidth || 32) + 4;
            if (rtl) { state.x -= width; }
            try {
                return processIcon.apply(this, arguments);
            } finally {
                if (rtl) { state.x -= width; }
            }
        };
    }

    if (Window_Base.prototype.drawTextEx) {
        var _drawTextEx = Window_Base.prototype.drawTextEx;
        Window_Base.prototype.drawTextEx = function(text, x, y, width) {
            if (inTextExMeasure || typeof text !== "string" || !text || !this.contents) {
                return _drawTextEx.apply(this, arguments);
            }
            var prevScale = this._ttfScale;
            var converted;
            try { converted = convertedFor(this, text); }
            catch (e) { return _drawTextEx.apply(this, arguments); }
            noteWindowDraw(this, true, text, converted.display);
            var rendered = converted.display;
            var std = standardFontSizeOf(this);
            var bounded = typeof width === "number" && width > 0;
            if (!bitmapWindows.has(this.contents)) bitmapWindows.set(this.contents, this);
            var available = contentsRight(this.contents) - (x || 0);
            var availW = bounded ? Math.min(width, available) : available;
            var boxH = (this.innerHeight || this.contents.height || 0) - (y || 0);
            var cellW = null;
            var unchangedWidth;
            var rtl = rtlTarget || rtlText(rendered);
            var fitted;
            var paint;
            if (rendered !== converted.original && !/[\x00-\x09\x0b-\x1f]/.test(converted.original)) {
                unchangedWidth = widthOfUnchangedText(this, converted.original, std);
            }
            if (CFG.enabled && CFG.fitMulti && !isExcluded(this) && std > 0 && availW > 0) {
                inTextExMeasure = true;
                var savedSize = this.contents.fontSize;
                try {
                    var capKind = "";
                    if (!bounded) {
                        var cap = cellWidthOf(this);
                        if (cap > 0) {
                            capKind = " cell";
                        } else {
                            var cell = learnedCellOf(this, x || 0, y || 0, std);
                            if (cell) {
                                capKind = " learned";
                                cellW = cell.valueLeft - (x || 0);
                                cap = Math.max(1, cellW - 4);
                            }
                        }
                        if (cap > 0 && cap < availW) {
                            availW = cap;
                        }
                    }
                    var lineH = this.lineHeight ? this.lineHeight() : 36;
                    var singleRow = /^(Window_BattleLog|Window_ChoiceList|Window_NameBox)$/
                        .test(windowClassOf(this));
                    // MV 1.6.2 Window_Help.refresh passes no width, but its
                    // contents bitmap is the whole description's layout box.
                    var help = windowClassOf(this) === "Window_Help";
                    var wrapping = (bounded || help) && !singleRow && boxH >= 2 * lineH;
                    this.contents.fontSize = std;
                    if (wrapping) {
                        rendered = wrapDisplay(this, rendered, availW, std);
                    }
                    var fitHeight = (wrapping || CFG.fitMessages) && boxH > 0 ? boxH : 0;
                    fitted = shrinkRich(this, rendered, availW, fitHeight, x || 0, y || 0, std);
                    if (fitted.size < std) {
                        noteTfit(fitted.size / std, "textEx" + capKind, windowClassOf(this), rendered);
                        this._ttfScale = fitted.size / std;
                    }
                    paint = fitted.measured && richPaintFor(this.contents, rendered, x || 0, availW,
                        fitted.measured.width, fitted.size, rtl);
                } catch (e) { this._ttfScale = prevScale; }
                finally {
                    this.contents.fontSize = savedSize;
                    inTextExMeasure = false;
                }
            }
            // Stock battle logs reach this draw path from drawLineText. Their
            // _lines array and addText/push methods are never touched.
            var scope = {
                win: this, source: text, prepared: rendered, used: false,
                right: !IS_MZ && rtl ? (x || 0) + availW : null,
                liveRich: converted.liveRich
            };
            if (IS_MZ && rtl && (!bounded || availW !== width)) {
                arguments[3] = availW;
                arguments.length = Math.max(arguments.length, 4);
            }
            if (overflowMonitor() && std > 0 && availW > 0) {
                var savedFont = this.contents.fontSize;
                inTextExMeasure = true;
                try {
                    this.contents.fontSize = this._ttfScale ?
                        Math.min(std, Math.max(MIN_FONT, Math.floor(std * this._ttfScale))) : std;
                    var measured = fitted && fitted.measured ||
                        measureText(this, rendered, availW, true, x || 0, y || 0);
                    measureDrawOverflow(this.contents, rendered, x || 0, y || 0, availW, boxH,
                        measured.width, measured.height, {
                            align: rtl ? "right" : "left", cellW: cellW, probeCell: !bounded && !rtl,
                            paintWidth: paint ? paint.width : undefined, atLimits: Boolean(paint),
                            clipped: Boolean(paint)
                        });
                } catch (e) { /* diagnostics cannot interfere with drawing */ }
                finally {
                    this.contents.fontSize = savedFont;
                    inTextExMeasure = false;
                }
            }
            var previousRich = inRichDraw;
            var previousPaint = richPaint;
            var context = this.contents._context || this.contents.context;
            var clipped = paint && clipText(context, paint.clipX, paint.clipWidth, this.contents.height);
            inRichDraw = true;
            richPaint = paint;
            displayDepth++;
            try {
                var result = drawWithConversion(this, scope, _drawTextEx, arguments);
                if (typeof result !== "number") { return result; }
                if (unchangedWidth !== undefined) { return unchangedWidth; }
                return scope.mvState ? (scope.right - scope.mvState.x) : result;
            } finally {
                displayDepth--;
                if (clipped) { context.restore(); }
                richPaint = previousPaint;
                inRichDraw = previousRich;
                this._ttfScale = prevScale;
            }
        };
    }

    // ------------------------------------------------------------------
    // Live redraw: an answer that arrives through the live table
    // while its text is on screen. Draws record what they showed; a poll
    // that brings new rows redraws each record whose answer changed.
    // ------------------------------------------------------------------
    var liveRedrawing = false;
    var windowDraws = new WeakMap();
    var drawnWindows = [];
    var looseObjects = [];
    var looseDraws = new WeakMap();
    var looseBitmaps = [];
    var messageWindows = [];
    var messageShown = new WeakMap();
    var messagePauses = new WeakMap();
    var messagePages = new WeakMap();
    var messagePending = new WeakMap();
    var messageCheap = new WeakMap();

    function noteWindowDraw(win, rich, raw, shown) {
        if (!win || typeof raw !== "string" || !raw ||
            typeof Window_Message !== "undefined" && win instanceof Window_Message) { return; }
        var record = windowDraws.get(win);
        if (!record || record.count >= 256) {
            if (!record && drawnWindows.indexOf(win) < 0) {
                drawnWindows.push(win);
                if (drawnWindows.length > 128) { drawnWindows = drawnWindows.filter(onScreen).slice(-128); }
            }
            record = { count: 0, texts: Object.create(null) };
            windowDraws.set(win, record);
        }
        var key = (rich ? "x" : "p") + raw;
        if (!(key in record.texts)) { record.count++; }
        record.texts[key] = shown;
    }

    function noteLooseDraw(object, raw, shown, route) {
        if (typeof raw !== "string" || !raw) { return; }
        if (object) {
            if (!looseDraws.has(object)) {
                looseObjects.push(object);
                if (looseObjects.length > 256) { looseObjects.shift(); }
            }
            looseDraws.set(object, { raw: raw, shown: shown, route: route });
            return;
        }
        // A bitmap the plugin painted directly: it cannot be redrawn here.
        if (raw !== shown || liveRedrawing) { return; }
        for (var i = 0; i < looseBitmaps.length; i++) {
            if (looseBitmaps[i] === raw) { return; }
        }
        looseBitmaps.push(raw);
        if (looseBitmaps.length > 64) { looseBitmaps.shift(); }
    }

    function noteMessage(win, converted) {
        if (messageWindows.indexOf(win) < 0) {
            messageWindows.push(win);
            if (messageWindows.length > 8) { messageWindows.shift(); }
        }
        messageShown.set(win, converted);
        messageCheap.set(win, messageKey(messageRows()));
    }

    // On the running scene, and not hidden by itself or a parent. Without a
    // scene manager (the fixtures) everything recorded counts as shown.
    function onScreen(object) {
        var scene = typeof SceneManager !== "undefined" && SceneManager._scene;
        for (var node = object, depth = 0; node && depth < 64; node = node.parent, depth++) {
            if (node.visible === false) { return false; }
            if (scene && node === scene) { return true; }
        }
        return !scene;
    }

    function staleWindow(win) {
        var record = windowDraws.get(win);
        if (!record) { return false; }
        for (var key in record.texts) {
            var raw = key.slice(1);
            var now = key.charAt(0) === "x" ? convertedFor(win, raw).display : plainFor(win, raw);
            if (now !== record.texts[key]) { return true; }
        }
        return false;
    }

    function refreshWindow(win) {
        // Scrolling text restarts from the bottom on refresh.
        if (typeof Window_ScrollText !== "undefined" && win instanceof Window_ScrollText) { return false; }
        windowDraws.delete(win);
        if (typeof Window_ChoiceList !== "undefined" && win instanceof Window_ChoiceList) {
            // A longer answer needs the wider choice box the engine computes.
            if (typeof win.updatePlacement === "function") { win.updatePlacement(); }
            if (IS_MZ && typeof win.createContents === "function") { win.createContents(); }
        } else if (IS_MZ && typeof Window_NameBox !== "undefined" && win instanceof Window_NameBox &&
            typeof win.start === "function") {
            win.start();
            return true;
        }
        if (typeof win.refresh !== "function") { return false; }
        win.refresh();
        return true;
    }

    function windowName(win) {
        return "window " + (windowClassOf(win) || "unnamed");
    }

    function liveRedraw(force) {
        liveRedrawing = true;
        try {
            messageWindows.forEach(function(win) {
                try {
                    var stale = messageStale(win);
                    if (stale === "blocked") {
                        playEvents.stale(messageRows().join("\n"), windowName(win));
                    } else if (stale) {
                        messagePending.set(win, stale);
                    }
                    redrawMessageWhenReady(win);
                } catch (e) { /* the engine keeps its page */ }
            });
            drawnWindows = drawnWindows.filter(onScreen);
            drawnWindows.forEach(function(win) {
                try {
                    var stale = staleWindow(win);
                    if (!stale && !force) { return; }
                    var record = windowDraws.get(win);
                    if (!refreshWindow(win)) {
                        if (!stale) { windowDraws.set(win, record); return; }
                        // Report only what changed; keep the record so the
                        // next poll does not report it again.
                        windowDraws.set(win, record);
                        for (var key in record.texts) {
                            var raw = key.slice(1);
                            var now = key.charAt(0) === "x" ? convertedFor(win, raw).display : plainFor(win, raw);
                            if (now !== record.texts[key]) {
                                playEvents.stale(raw, windowName(win));
                                record.texts[key] = now;
                            }
                        }
                    }
                } catch (e) { playEvents.stale(windowClassOf(win), windowName(win)); }
            });
            looseObjects = looseObjects.filter(function(object) {
                var draw = looseDraws.get(object);
                if (!draw || !onScreen(object)) { return Boolean(draw); }
                displayContext.depth++;
                try {
                    if (displayReplacement(draw.raw, draw.route, object) !== draw.shown) {
                        // The setter substitutes again and records the answer.
                        object.text = draw.raw;
                        looseDraws.set(object, { raw: draw.raw, shown: object.text, route: draw.route });
                    }
                } catch (e) { playEvents.stale(draw.raw, draw.route); }
                finally { displayContext.depth--; }
                return true;
            });
            looseBitmaps = looseBitmaps.filter(function(raw) {
                if (substitute(raw) === raw) { return true; }
                playEvents.stale(raw, "bitmap");
                return false;
            });
        } finally { liveRedrawing = false; }
    }

    function messageHasText() {
        if (typeof $gameMessage === "undefined" || !$gameMessage) { return false; }
        if (typeof $gameMessage.hasText === "function") { return $gameMessage.hasText(); }
        return Array.isArray($gameMessage._texts) && $gameMessage._texts.length > 0;
    }

    function messageRows() {
        if (typeof $gameMessage === "undefined" || !$gameMessage) { return []; }
        return Array.isArray($gameMessage._texts) ? $gameMessage._texts.slice() : [];
    }

    // What the live table says for each raw line, without running any
    // engine or plugin code: a change means an answer arrived.
    function messageKey(rows) {
        return rows.map(function(row) {
            return substituteRaw(row) + "\u0000" + substituteRich(String(row).replace(/\\/g, "\x1b"));
        }).join("\u0001");
    }

    // A redraw replays the page through the engine. Only the engine's own
    // display codes are known to have no effect beyond the text: any other
    // code (a plugin's sound, picture, switch or event) skips the redraw.
    function standardRawCodes(text) {
        var code = /\\([A-Za-z]+|[^A-Za-z])/g, match;
        while ((match = code.exec(text))) {
            var name = match[1];
            if (/^[A-Za-z]/.test(name) ? !/^(?:C|I|V|N|P|G|PX|PY|FS)$/i.test(name) :
                "{}\\.|!><^".indexOf(name) < 0) { return false; }
        }
        return true;
    }

    function standardConvertedCodes(text) {
        var code = /\x1b([A-Za-z]+|[^A-Za-z])/g, match;
        while ((match = code.exec(text))) {
            var name = match[1];
            if (/^[A-Za-z]/.test(name) ? !/^(?:C|I|PX|PY|FS)$/i.test(name) :
                "{}.|!><^".indexOf(name) < 0) { return false; }
        }
        return true;
    }

    // The page's new converted text and conversion scope; "blocked" when an
    // answer arrived for a page that cannot be redrawn; null otherwise.
    function messageStale(win) {
        if (!messageShown.has(win) || !messageHasText() || typeof $gameMessage.allText !== "function") {
            return null;
        }
        var rows = messageRows();
        var changed = messageKey(rows) !== messageCheap.get(win);
        if (!rows.every(function(row) {
            return standardRawCodes(row) && standardRawCodes(substituteRaw(row));
        })) {
            return changed ? "blocked" : null;
        }
        var scope = {
            win: win, source: null, prepared: null, used: false, right: null, message: $gameMessage
        };
        var now = drawWithConversion(win, scope, function() {
            return this.convertEscapeCharacters($gameMessage.allText());
        }, []);
        if (typeof now !== "string" || now === messageShown.get(win)) { return null; }
        if (!standardConvertedCodes(now)) { return "blocked"; }
        return { text: now, scope: scope };
    }

    // Mid-typing the page waits: the redraw happens at the next pause or
    // once the text is complete, so no wait or input is replayed.
    function messageReady(win) {
        if (!messagePending.has(win) || !messageHasText()) { return false; }
        if (typeof win.isOpen === "function" && !win.isOpen()) { return false; }
        if (typeof win.isClosing === "function" && win.isClosing()) { return false; }
        return Boolean(win.pause) || !win._textState;
    }

    // A text state for the open window, as the engine's start builds it.
    // Built here: startMessage is never called again for a redraw, so no
    // plugin hooked on it (a backlog, a voice) runs twice.
    function messageState(win, text) {
        if (!IS_MZ || typeof win.createTextState !== "function") { return { index: 0, text: text }; }
        var state = win.createTextState("", 0, 0, 0);
        state.text = text;
        state.index = 0;
        if (typeof Utils !== "undefined" && Utils && typeof Utils.containsArabic === "function") {
            state.rtl = Utils.containsArabic(text);
            if (typeof win.createTextBuffer === "function") { state.buffer = win.createTextBuffer(state.rtl); }
        }
        state.x = typeof win.newLineX === "function" ? win.newLineX(state) : 0;
        state.startX = state.x;
        return state;
    }

    // A new page on the open window without newPage: clear, font, face and
    // position only. The message's flags, name box and inputs stay.
    function messagePage(win, state) {
        if (win.contents && typeof win.contents.clear === "function") { win.contents.clear(); }
        if (typeof win.resetFontSettings === "function") { win.resetFontSettings(); }
        if (typeof $gameMessage.faceName === "function" && $gameMessage.faceName() &&
            typeof win.drawMessageFace === "function") {
            win.drawMessageFace();
        }
        if (IS_MZ) {
            state.x = state.startX;
            state.y = 0;
            if (typeof win.calcTextHeight === "function") { state.height = win.calcTextHeight(state); }
        } else {
            state.x = state.left = typeof win.newLineX === "function" ? win.newLineX() : 0;
            state.y = 0;
            if (typeof win.calcTextHeight === "function") { state.height = win.calcTextHeight(state, false); }
            if (state._ttfRtl && win.contents) { state.left = state.x = win.contents.width - state.x; }
        }
    }

    var messagePaintScope = null;
    var messageFit = null;
    function redrawMessageWhenReady(win) {
        if (!messageReady(win)) { return; }
        var pending = messagePending.get(win);
        messagePending.delete(win);
        var ended = !win._textState;
        var saved = {
            pause: win.pause, wait: win._waitCount, skip: win._pauseSkip,
            scale: win._ttfScale
        };
        var pauses = messagePauses.get(win) || 0;
        var pages = messagePages.get(win) || 1;
        var state = messageState(win, pending.text);
        var restoreSound = muteSoundEffects();
        try {
            win._textState = state;
            win._ttfScale = null;
            messagePage(win, state);
            if (messageFit) { messageFit(win, pending.scope, state); }
            else { state._ttfUnwrapped = state.text; }
            noteMessage(win, state._ttfUnwrapped);
            messagePauses.set(win, 0);
            replayMessage(win, state, ended, pauses, pages);
        } finally {
            restoreSound();
            messagePauses.set(win, pauses);
            messagePages.set(win, pages);
        }
        win._showFast = false;
        win._lineShowFast = false;
        win._waitCount = saved.wait || 0;
        win._pauseSkip = saved.skip;
        var atEnd = typeof win.isEndOfText === "function" ? win.isEndOfText(state) :
            state.index >= state.text.length;
        if (ended) {
            // The input that followed the text (choices, a number) stays open.
            win._textState = null;
            win.pause = saved.pause;
        } else {
            // Text that now ends sooner lets the engine finish it normally.
            win.pause = atEnd ? false : saved.pause;
        }
    }

    // A text-sound plugin plays a sound effect per character; the replay
    // draws characters the player already heard.
    function muteSoundEffects() {
        if (typeof AudioManager === "undefined" || !AudioManager) { return function() {}; }
        var saved = {};
        ["playSe", "playStaticSe"].forEach(function(name) {
            if (typeof AudioManager[name] === "function") {
                saved[name] = Object.prototype.hasOwnProperty.call(AudioManager, name) ?
                    AudioManager[name] : null;
                AudioManager[name] = function() {};
            }
        });
        return function() {
            Object.keys(saved).forEach(function(name) {
                if (saved[name]) { AudioManager[name] = saved[name]; }
                else { delete AudioManager[name]; }
            });
        };
    }

    function replayMessage(win, state, ended, pauses, pages) {
        function atEnd() {
            return typeof win.isEndOfText === "function" ? win.isEndOfText(state) :
                state.index >= state.text.length;
        }
        function replay() {
            // Draw the pages again up to the pause the player is at.
            var page = 1;
            while (!atEnd()) {
                if (typeof win.needsNewPage === "function" && win.needsNewPage(state)) {
                    // Never past the page the player is on.
                    if (!ended && page >= pages) { break; }
                    page++;
                    messagePage(win, state);
                }
                win.processCharacter(state);
                if (!ended && pauses > 0 && (messagePauses.get(win) || 0) >= pauses) { break; }
            }
            if (typeof win.flushTextState === "function") { win.flushTextState(state); }
        }
        if (messagePaintScope) { messagePaintScope(win, replay, []); } else { replay(); }
    }

    function installMessageRedraw(message, paint, fit) {
        messagePaintScope = paint;
        messageFit = fit;
        var startMessage = message.startMessage;
        message.startMessage = function() {
            messagePauses.set(this, 0);
            messagePages.set(this, 0);
            messagePending.delete(this);
            return startMessage.apply(this, arguments);
        };
        if (message.newPage) {
            var newPage = message.newPage;
            message.newPage = function() {
                messagePages.set(this, (messagePages.get(this) || 0) + 1);
                return newPage.apply(this, arguments);
            };
        }
        if (message.startPause) {
            var startPause = message.startPause;
            message.startPause = function() {
                messagePauses.set(this, (messagePauses.get(this) || 0) + 1);
                return startPause.apply(this, arguments);
            };
        }
        if (message.update) {
            var update = message.update;
            message.update = function() {
                try { if (messagePending.has(this)) { redrawMessageWhenReady(this); } }
                catch (e) { messagePending.delete(this); }
                return update.apply(this, arguments);
            };
        }
    }

    // ExternMessage's convertMessageCommandCore emits one 401 per source
    // line and explicit 101 boundaries. Extra visual lines can turn those
    // boundaries into additional waits, so apply shrink-only to those pages.
    var fixedMessagePages = new WeakSet();
    if (typeof $externMessage !== "undefined" &&
        typeof convertMessageCommandCore === "function" &&
        typeof Game_Interpreter !== "undefined" && typeof Game_Message !== "undefined") {
        var csvCommands = new WeakSet();
        var csvInterpreter = null;
        var convertCsv = convertMessageCommandCore;
        convertMessageCommandCore = function(dest, images, text, context, depth) {
            var before = dest.length;
            var result = convertCsv.apply(this, arguments);
            if (depth > 0) {
                for (var i = before; i < dest.length; i++) {
                    if (dest[i].code === 401) { csvCommands.add(dest[i]); }
                }
            }
            return result;
        };
        var interpretMessage = Game_Interpreter.prototype.command101;
        var trackCsvMessage = function() {
            var previous = csvInterpreter;
            csvInterpreter = this;
            try { return interpretMessage.apply(this, arguments); }
            finally { csvInterpreter = previous; }
        };
        // ExternMessage checks this identity in DataManager.createGameObjects.
        // Preserve its reference only if the active handler still matches it.
        if ($externMessage && $externMessage.replaceCommand101 === interpretMessage) {
            $externMessage.replaceCommand101 = trackCsvMessage;
        }
        Game_Interpreter.prototype.command101 = trackCsvMessage;
        var addMessage = Game_Message.prototype.add;
        Game_Message.prototype.add = function(text) {
            if (csvInterpreter && csvCommands.has(csvInterpreter.currentCommand())) {
                fixedMessagePages.add(this);
            }
            return addMessage.apply(this, arguments);
        };
        var clearMessage = Game_Message.prototype.clear;
        Game_Message.prototype.clear = function() {
            fixedMessagePages.delete(this);
            return clearMessage.apply(this, arguments);
        };
    }

    if (typeof Game_Message !== "undefined" && Game_Message.prototype.allText) {
        var reportedText = Game_Message.prototype.allText;
        Game_Message.prototype.allText = function() {
            var text = reportedText.apply(this, arguments);
            try {
                if (Array.isArray(this._texts)) { this._texts.forEach(playEvents.note); }
            } catch (e) { /* reporting must not interrupt the game */ }
            return text;
        };
    }
    if (typeof Window_ChoiceList !== "undefined" && Window_ChoiceList.prototype.start) {
        var startChoices = Window_ChoiceList.prototype.start;
        Window_ChoiceList.prototype.start = function() {
            try {
                if (typeof $gameMessage !== "undefined" && $gameMessage && $gameMessage.choices) {
                    $gameMessage.choices().forEach(playEvents.note);
                }
            } catch (e) { /* reporting must not interrupt the game */ }
            return startChoices.apply(this, arguments);
        };
    }

    if (typeof Window_Message !== "undefined" && Window_Message.prototype.startMessage) {
        var message = Window_Message.prototype;
        var wrappedMessages = new WeakSet();
        var liveRichMessages = new WeakSet();
        var messageGeometry = new WeakMap();
        var messagePaint = new WeakMap();

        function fitMessageSize(win, text, left, width, height, base) {
            var wasMeasuring = inTextExMeasure;
            inTextExMeasure = true;
            try {
                return shrinkRich(win, text, width, height, left, 0, base, true);
            } finally {
                win.contents.fontSize = base;
                inTextExMeasure = wasMeasuring;
            }
        }

        function inspectMessage(win, state, geometry) {
            var contents = win.contents;
            var boxH = contents && visibleHeight(win);
            var width = contents && visibleWidth(win) - geometry.left;
            if (!(boxH > 0 && width > 0 && state.index > 0)) { return; }
            // Custom message windows can have an empty bitmap at start and
            // size it during opening. Measure when the renderer has begun.
            messageGeometry.delete(state);
            var savedSize = contents.fontSize;
            var wasMeasuring = inTextExMeasure;
            inTextExMeasure = true;
            try {
                contents.fontSize = geometry.size;
                var fitted = measureText(win, geometry.text, width, true, geometry.left, 0);
                var lines = splitPages(geometry.text).reduce(function(maximum, page) {
                    return Math.max(maximum, page.split("\n").length);
                }, 0);
                var pitch = fitted.height / lines;
                var paint = messagePaint.get(state);
                measureDrawOverflow(contents, state._ttfUnwrapped, geometry.left, 0, width, boxH,
                    fitted.width, fitted.height, {
                        align: geometry.rtl ? "right" : "left", cellW: null,
                        paintWidth: paint ? paint.width : undefined, atLimits: Boolean(paint),
                        clipped: Boolean(paint),
                        message: {
                            lines: lines, capacity: pitch > 0 ? Math.floor(boxH / pitch) : lines,
                            nativePages: !geometry.fixedPage && typeof win.needsNewPage === "function"
                        }
                    });
            } catch (e) { /* diagnostics cannot interfere with drawing */ }
            finally {
                contents.fontSize = savedSize;
                inTextExMeasure = wasMeasuring;
            }
        }

        if (message.needsNewPage) {
            var needsNewPage = message.needsNewPage;
            message.needsNewPage = function(state) {
                if (needsNewPage.apply(this, arguments)) { return true; }
                // MV 1.6.2 and MZ 1.3.3 both pause on a newline when this
                // predicate is true. Put our extra visual lines on their
                // own page even if a fixed-row layout counts authored lines.
                return wrappedMessages.has(state) && state.index < state.text.length &&
                    state.y > 0 && state.y + state.height > visibleHeight(this);
            };
        }
        var _startMessage = message.startMessage;
        message.startMessage = function() {
            var scope = {
                win: this, source: null, prepared: null, used: false, right: null,
                message: typeof $gameMessage !== "undefined" ? $gameMessage : null
            };
            this._ttfScale = null;
            var result = drawWithConversion(this, scope, _startMessage, arguments);
            var state = this._textState;
            if (!this.contents || !state || typeof state.text !== "string") { return result; }
            fitMessageState(this, scope, state);
            noteMessage(this, state._ttfUnwrapped);
            return result;
        };
        // Wrap and fit a converted message text state: the engine's start,
        // and a live redraw on the open window.
        function fitMessageState(win, scope, state) {
            fitMessageWith.call(win, scope, state);
        }
        function fitMessageWith(scope, state) {
            if (scope.rawMessageLines) { liveRichMessages.add(state); }
            // The monitor and backstop identify a logical line before wrapping
            // adds visual breaks that do not occur in the draw-time lookup.
            state._ttfUnwrapped = state.text;
            var rtl = rtlTarget || rtlText(state.text);
            var shownWidth = visibleWidth(this);
            var left = IS_MZ && state.rtl ? shownWidth - state.x : state.x || 0;
            var availW = shownWidth - left;
            if (!IS_MZ && rtl) {
                state._ttfRtl = true;
                state.left = state.x = availW;
            }
            if (!CFG.enabled || isExcluded(this) || availW <= 0) { return; }
            try {
                var base = this.contents.fontSize;
                if (base <= 0) { return; }
                var fixedPage = typeof $gameMessage !== "undefined" && fixedMessagePages.has($gameMessage);
                if (!fixedPage) {
                    state.text = wrapDisplay(this, state.text, availW, base);
                    if (this.constructor === Window_Message && state.text !== state._ttfUnwrapped &&
                        !/[\f\x1b]/.test(state._ttfUnwrapped)) {
                        wrappedMessages.add(state);
                    }
                }
                var heightLimit = CFG.fitMessages || fixedPage ? visibleHeight(this) : 0;
                var fit = fitMessageSize(this, state.text, left, availW, heightLimit, base);
                var fs = fit.size;
                if (fit.text && fit.text !== state.text) {
                    noteTfit(fs / base, "message size codes", "Window_Message", state.text);
                    state.text = fit.text;
                }
                if (fs < base) {
                    noteTfit(fs / base, "message", "Window_Message", state.text);
                    this._ttfScale = fs / base;
                    this.contents.fontSize = fs;
                }
                if (typeof this.calcTextHeight === "function") {
                    state.height = this.calcTextHeight(state, false);
                }
                var paint = fit.measured && richPaintFor(this.contents, state.text, left, availW,
                    fit.measured.width, fs, rtl);
                if (paint) messagePaint.set(state, paint);
                if (overflowMonitor()) {
                    messageGeometry.set(state, {
                        left: left, rtl: rtl, fixedPage: fixedPage, size: this.contents.fontSize, text: state.text
                    });
                }
            } catch (e) { this._ttfScale = null; }
        }
        // The paint scope of one message draw: clip, rich-draw flags, DOM
        // attribution. Engine updates and live redraws both use it.
        function paintMessage(win, draw, args) {
                var state = win._textState;
                var geometry = state && messageGeometry.get(state);
                var paint = state && messagePaint.get(state);
                var previousRich = inRichDraw;
                var previousPaint = richPaint;
                if (paint && (paint.bitmap !== win.contents ||
                    visibleWidth(win) !== paint.clipX + paint.clipWidth)) {
                    messagePaint.delete(state);
                    paint = null;
                }
                var context = paint && (win.contents._context || win.contents.context);
                var clipped = paint && clipText(context, paint.clipX, paint.clipWidth, win.contents.height);
                // Early MV's V8 rejects a missing WeakSet key. The engine
                // calls updateMessage even when no text state is active.
                var domBefore = state && liveRichMessages.has(state) && beginRichDomDraw();
                inRichDraw = true;
                richPaint = paint;
                displayDepth++;
                try {
                    var result = draw.apply(win, args);
                    if (geometry && overflowMonitor()) { inspectMessage(win, state, geometry); }
                    return result;
                }
                finally {
                    displayDepth--;
                    if (clipped) { context.restore(); }
                    richPaint = previousPaint;
                    inRichDraw = previousRich;
                    finishRichDomDraw(domBefore, true);
                }
        }
        if (message.updateMessage) {
            var updateMessage = message.updateMessage;
            message.updateMessage = function() {
                return paintMessage(this, updateMessage, arguments);
            };
        }
        installMessageRedraw(message, paintMessage, fitMessageState);
        if (IS_MZ && message.canBreakHere) {
            var canBreakHere = message.canBreakHere;
            message.canBreakHere = function(state) {
                // Flush contiguous bidi prose as a unit. A space can be
                // internal to a number or embedded left-to-right prose.
                var next = state.text.charCodeAt(state.index);
                if (state.rtl && next >= 0x20) { return false; }
                return canBreakHere.apply(this, arguments);
            };
        }
        if (!IS_MZ && message.newPage) {
            var newPage = message.newPage;
            message.newPage = function(state) {
                var result = newPage.apply(this, arguments);
                if (state._ttfRtl) { state.left = state.x = this.contents.width - state.x; }
                return result;
            };
        }
        if (message.drawMessageFace && message.drawFace) {
            var drawMessageFace = message.drawMessageFace;
            var drawFace = message.drawFace;
            var faceWindow = null;
            message.drawMessageFace = function() {
                var previous = faceWindow;
                faceWindow = this;
                try { return drawMessageFace.apply(this, arguments); }
                finally { faceWindow = previous; }
            };
            message.drawFace = function(name, index, x, y, width, height) {
                if (this === faceWindow && this._textState &&
                    (this._textState.rtl || this._textState._ttfRtl)) {
                    var faceWidth = ImageManager.faceWidth || Window_Base._faceWidth;
                    if (faceWidth > 0) { arguments[2] = this.contents.width - faceWidth - (IS_MZ ? 4 : 0); }
                }
                return drawFace.apply(this, arguments);
            };
        }
    }

    installDisplayBackstop();
    pollLiveTable();
    // Load-time translation keeps its live answers in the translation file:
    // its plugin hands the drawn rows here and asks for the redraw. `force`
    // redraws every window on screen, for answers that changed the data.
    window.__rpgmrtLiveRows = {
        apply: function(rows) {
            var indices = Object.create(null);
            if (backstopTable) {
                backstopTable.patterns.forEach(function (row, index) { indices[patternKey(row)] = index; });
            }
            rows.forEach(function(row) {
                try { applyLiveRow(row, indices); } catch (e) { /* one bad row is skipped */ }
            });
            installDisplayBackstop();
            if (domBackstop && document.body) translateDom(document.body);
        },
        redraw: function(force) { liveRedraw(force); }
    };
    try { installPlayEvents(); } catch (e) { /* reporting is optional */ }
    TFIT_STATS.geometry = true;
    console.log(PLUGIN_NAME + " v1.1.10: text-fit hooks active (" +
        (IS_MZ ? "MZ" : "MV") + ", re-entry guarded)");
}());
