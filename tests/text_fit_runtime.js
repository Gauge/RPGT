// The text_fit_runtime Cargo test runs these engine stubs with Node.js.
"use strict";
const assert = require("node:assert/strict");
const fs = require("node:fs");
const { readFileSync } = fs;
const { tmpdir } = require("node:os");
const { join } = require("node:path");
const { createContext, runInContext } = require("node:vm");

const plugin = readFileSync(join(__dirname, "../assets/TranslatorTextFit.js"), "utf8");
const stub = String.raw`
    window = globalThis;
    var console = { log: function() {}, warn: function(message) { warnings.push(message); } };
    var warnings = [];
    var drawn = [];
    var controls = [];
    var data = { entries: ["Runtime greeting"], party: ["Mira"] };
    var variables = { 1: 27 };
    var switches = { 4: true };
    var message = { lines: ["Runtime greeting", "Gained \\V[1] gold"] };
    var readVariables = 0;
    var PluginManager = { parameters: function() { return params; } };
    var ImageManager = { iconWidth: 32, faceWidth: 100 };
    function Path2D() {}
    Path2D.prototype.rect = function(x, y, width, height) {
        this.box = [x, y, width, height];
    };
    function Bitmap(width, height) {
        this.fontSize = 20;
        this.width = width || 440;
        this.height = height || 160;
        this.context = {
            direction: "ltr",
            clips: [],
            save: function() { this.clips.push(this.bounds); },
            restore: function() { this.bounds = this.clips.pop(); },
            clip: function(path) { this.bounds = path.box; }
        };
    }
    Bitmap.prototype.measureTextWidth = function(text) {
        return Array.from(String(text).replace(/[\u202b\u202c\u0300-\u036f\u0e31\u0e34-\u0e3a]/g, ""))
            .length * this.fontSize / 2;
    };
    Bitmap.prototype.drawText = function(text, x, y, maxWidth, h, align) {
        drawn.push({ text: text, x: x, y: y, width: maxWidth,
            ink: this.measureTextWidth(text), size: this.fontSize,
            direction: this.context.direction, align: align, clip: this.context.bounds });
    };

    function Window_Base(w, h) { this.contents = new Bitmap(w, h); }
    Window_Base.prototype.standardFontSize = function() { return 20; };
    Window_Base.prototype.lineHeight = function() { return this.contents.fontSize + 4; };
    Window_Base.prototype.calcTextHeight = function() { return this.lineHeight(); };
    Window_Base.prototype.resetFontSettings = function() { this.contents.fontSize = 20; };
    Window_Base.prototype.textWidth = function(text) { return this.contents.measureTextWidth(text); };
    Window_Base.prototype.drawText = function(text, x, y, width, align) {
        this.contents.drawText(text, x, y, width, this.lineHeight(), align);
    };
    Window_Base.prototype.convertEscapeCharacters = function(text) {
        return text.replace(/\\/g, "\x1b")
            .replace(/\x1bV\[(\d+)\]/g, function(_, id) { readVariables++; return variables[id]; })
            .replace(/\x1bN\[(\d+)\]/g, function(_, id) { return data.party[id - 1] || ""; });
    };
    Window_Base.prototype.processNormalCharacter = function(state) {
        var text = state.text[state.index++];
        var width = this.textWidth(text);
        this.contents.drawText(text, state.x, state.y, width * 2, state.height);
        state.x += width;
    };
    Window_Base.prototype.processDrawIcon = function(icon, state) {
        if (state.drawing !== false) { controls.push([icon, state.x + 2]); }
        state.x += 36;
    };
    Window_Base.prototype.processCharacter = function(state) {
        var c = state.text[state.index];
        if (c === "\n" || c === "\f") {
            state.index++;
            state.x = mz ? state.startX : state.left;
            state.y += state.height;
        } else if (c === "\x1b") {
            var code = /^\x1b([CI]|P[XY]|FS)\[(\d+)\]/.exec(state.text.slice(state.index));
            state.index += code[0].length;
            if (code[1] === "I") { this.processDrawIcon(Number(code[2]), state); }
            else if (code[1] === "FS") { this.contents.fontSize = Number(code[2]); }
            else if (code[1] === "PX") { state.x = Number(code[2]); }
            else if (code[1] === "PY") { state.y = Number(code[2]); }
            else if (state.drawing !== false) { controls.push(code[0]); }
        } else if (mz) {
            state.buffer += c;
            state.index++;
            return;
        } else {
            this.processNormalCharacter(state);
        }
    };
    if (mz) {
        var processCharacter = Window_Base.prototype.processCharacter;
        Window_Base.prototype.createTextBuffer = function(rtl) { return rtl ? "\u202b" : ""; };
        Window_Base.prototype.createTextState = function(text, x, y, width) {
            return { text: this.convertEscapeCharacters(text), index: 0,
                x: x, startX: x, y: y, startY: y, width: width, rtl: false,
                height: this.lineHeight(), buffer: "", drawing: true, outputWidth: 0 };
        };
        Window_Base.prototype.flushTextState = function(state) {
            var width = this.textWidth(state.buffer);
            var x = state.rtl ? state.x - width : state.x;
            if (width && state.drawing) {
                this.contents.drawText(state.buffer, x, state.y, width, state.height);
            }
            state.x += state.rtl ? -width : width;
            state.buffer = this.createTextBuffer(state.rtl);
            state.outputWidth = Math.max(state.outputWidth, Math.abs(state.x - state.startX));
            state.outputHeight = state.y - state.startY + state.height;
        };
        Window_Base.prototype.processCharacter = function(state) {
            if (state.text.charCodeAt(state.index) < 32) { this.flushTextState(state); }
            processCharacter.call(this, state);
        };
        Window_Base.prototype.processAllText = function(state) {
            while (state.index < state.text.length) { this.processCharacter(state); }
            this.flushTextState(state);
        };
    }

    Window_Base.prototype.drawTextEx = function(text, x, y, width) {
        this.resetFontSettings();
        if (mz) {
            var state = this.createTextState(text, x, y, width);
            this.processAllText(state);
            return state.outputWidth;
        }
        var state = { text: this.convertEscapeCharacters(text), x: x, left: x,
                      y: y, index: 0, height: this.lineHeight() };
        while (state.index < state.text.length) { this.processCharacter(state); }
        return state.x - x;
    };

    function Window_Message(w, h) { Window_Base.call(this, w, h); }
    Window_Message.prototype = Object.create(Window_Base.prototype);
    Window_Message.prototype.constructor = Window_Message;
    Window_Message.prototype.newPage = function(state) {
        this.resetFontSettings();
        state.height = this.lineHeight();
        if (!mz) { state.x = state.left = 8; }
    };
    Window_Message.prototype.startMessage = function() {
        var text = message.allText ? message.allText() : message.lines.join("\n");
        var state = mz ? this.createTextState(text, 0, 0, 0) :
            { text: this.convertEscapeCharacters(text), index: 0, y: 0 };
        if (mz) { state.x = state.startX = state.rtl ? this.contents.width - 8 : 8; }
        this._textState = state;
        this.newPage(state);
    };
    Window_Message.prototype.updateMessage = function() {
        var state = this._textState;
        if (mz) { this.processAllText(state); }
        else { while (state.index < state.text.length) { this.processCharacter(state); } }
    };

    function Window_BattleLog() {
        Window_Base.call(this);
        this._lines = ["Mira found 42 items"];
    }
    Window_BattleLog.prototype = Object.create(Window_Base.prototype);
    Window_BattleLog.prototype.constructor = Window_BattleLog;
    Window_BattleLog.prototype.drawLineText = function(index) {
        this.drawTextEx(this._lines[index], 0, 0, this.contents.width);
    };
    var log = new Window_BattleLog();
    var byteState = function() {
        return JSON.stringify([data, variables, switches, message, log._lines]);
    };
`;

function runtime(mz, parameters = {}, setup = "", environment = {}, source = () => plugin) {
    const context = createContext({ mz, params: parameters, ...environment });
    const run = code => runInContext(code, context);
    run(stub);
    run(setup);
    run(source(run));
    return run;
}

// An engine-shaped MV/MZ message flow for live redraw: one character
// per update, a pause at each page end (processNewLine) and at the end of
// the text, and draws tagged with the bitmap's owner.
const messageEngine = String.raw`
    var bitmapDraw = Bitmap.prototype.drawText;
    Bitmap.prototype.drawText = function(text) {
        bitmapDraw.apply(this, arguments);
        drawn[drawn.length - 1].window = this.owner;
    };
    function Game_Message() { this._texts = []; this._choices = []; }
    Game_Message.prototype.add = function(text) { this._texts.push(text); };
    Game_Message.prototype.allText = function() { return this._texts.join("\n"); };
    Game_Message.prototype.hasText = function() { return this._texts.length > 0; };
    Game_Message.prototype.choices = function() { return this._choices; };
    var $gameMessage = message = new Game_Message();
    // An engine-shaped message window: one character per update, a
    // pause at each page end and at the end of the text.
    var pageLines = 2;
    Window_Message.prototype.isOpen = function() { return true; };
    Window_Message.prototype.isEndOfText = function(state) { return state.index >= state.text.length; };
    Window_Message.prototype.startPause = function() { this._waitCount = 10; this.pause = true; };
    Window_Message.prototype.needsNewPage = function(state) {
        return !this.isEndOfText(state) && state.y >= pageLines * state.height;
    };
    // A page starts where the message window's contents were last cleared.
    var pages = [];
    Bitmap.prototype.clear = function() { if (this.owner === "message") pages.push(drawn.length); };
    Window_Message.prototype.newLineX = function() { return 8; };
    var enginePage = Window_Message.prototype.newPage;
    Window_Message.prototype.newPage = function(state) {
        this.contents.clear();
        enginePage.call(this, state);
        state.y = 0;
    };
    // MV and MZ pause in processNewLine when the next line needs a page.
    Window_Message.prototype.processCharacter = function(state) {
        var line = state.y;
        Window_Base.prototype.processCharacter.call(this, state);
        if (state.y !== line && this.needsNewPage(state)) this.startPause();
    };
    Window_Message.prototype.updateMessage = function() {
        var state = this._textState;
        if (!state) return false;
        if (this.needsNewPage(state)) this.newPage(state);
        this.processCharacter(state);
        if (this.flushTextState) this.flushTextState(state);
        if (this.isEndOfText(state)) { this.startPause(); this._textState = null; }
        return true;
    };
    Window_Message.prototype.update = function() {
        if (this._waitCount > 0) { this._waitCount--; return; }
        if (this.pause) return;
        this.updateMessage();
    };
    var win = new Window_Message();
    win.contents.owner = "message";
    function type() { for (var i = 0; i < 200 && !win.pause; i++) win.update(); }
    function page() {
        return drawn.slice(pages[pages.length - 1]).filter(function(x) { return x.window === "message"; })
            .map(function(x) { return x.text; }).join("");
    }
`;

// Auto fix (src/autofix/tests/e2e.rs): draw a runtime-only literal in an
// empty working copy, append the live rows Auto fix wrote, poll once and
// draw again. Prints both draws and skips the fixtures below.
if (process.env.RPGMRT_AUTOFIX_DRAW) {
    const { rows, text } = JSON.parse(process.env.RPGMRT_AUTOFIX_DRAW);
    const root = fs.mkdtempSync(join(tmpdir(), "rpgt-autofix-draw-"));
    try {
        fs.writeFileSync(join(root, ".rpgmrt-source"), "");
        const table = join(root, "rpgmrt-live.jsonl");
        fs.writeFileSync(table, "");
        let poll;
        const run = runtime(true, {}, "", {
            Buffer,
            require,
            process: { cwd: () => root, versions: {} },
            setInterval(callback) { poll = callback; return 1; },
            clearInterval() {},
        });
        const draw = () => {
            run(`new Window_Base().drawText(${JSON.stringify(text)}, 0, 0, 440)`);
            return run("drawn[drawn.length - 1].text");
        };
        const before = draw();
        fs.appendFileSync(table, fs.readFileSync(rows));
        poll();
        const after = draw();
        process.stdout.write(JSON.stringify({ before, after }));
    } finally {
        fs.rmSync(root, { recursive: true, force: true });
    }
    process.exit(0);
}

// Auto fix with the real plugin (src/autofix/tests/e2e.rs): in the
// working copy, enter a map and stop on a message. The plugin's own event
// writer reports the untranslated lines; its live-table reader then polls
// until the page on screen changes, without the player advancing. Prints
// the page before and after, and exits.
if (process.env.RPGMRT_AUTOFIX_PLAY) {
    const { copy, map, lines, mz, seconds } = JSON.parse(process.env.RPGMRT_AUTOFIX_PLAY);
    let poll, tick;
    const run = runtime(mz, {}, messageEngine +
        "var $gameMap = { mapId: function() { return " + Number(map) + "; } };", {
            Buffer, require,
            process: { cwd: () => join(copy, mz ? "" : "www"), versions: {} },
            setInterval(callback) { poll = callback; return 1; },
            clearInterval() {},
            setTimeout(callback) { tick = callback; },
        });
    tick();
    const before = run("$gameMessage._texts = " + JSON.stringify(lines) +
        "; win.startMessage(); type(); page()");
    tick();
    process.stdout.write(JSON.stringify({ shown: before }) + "\n");
    const deadline = Date.now() + seconds * 1000;
    const wait = () => {
        poll();
        const after = run("page()");
        if (after !== before || Date.now() > deadline) {
            process.stdout.write(JSON.stringify({
                before, after, pause: run("win.pause"),
            }) + "\n");
            process.exit(0);
        }
        setTimeout(wait, 100);
    };
    wait();
} else {
function check(value, message) {
    assert.ok(value, message);
}

for (const mz of [false, true]) {
    const run = runtime(mz, {}, `
        var start = Window_Message.prototype.startMessage;
        var result = {};
        Window_Message.prototype.startMessage = function(skip) {
            if (!skip) start.apply(this, arguments);
            return result;
        };
    `);
    assert.equal(run("new Window_Message().startMessage(false) === result"), true);
    assert.equal(run("new Window_Message().startMessage(true) === result"), true);
}

const backstop = JSON.stringify({
    version: 1,
    exact: [["Runtime greeting", "Hola"], ["H", "DO NOT RE-TRANSLATE GLYPHS"],
        ["Hola", "DO NOT CHAIN"]],
    patterns: [
        [["Gained ", 0, " gold"], [0, " monedas ganadas"]],
        [["", 0, " found ", 1, " items"], [1, " objetos para ", 0]],
    ],
});

// Synthetic name boxes exercise the same width/placement lifecycle. Allow
// their fingerprint only in this test; production only accepts stock/YEP.
const nameBoxFixture = String.raw`
    var Graphics = { boxWidth: 816 };
    var Imported = { YEP_MessageCore: !mz };
    var parent = { x: 30, y: 160, width: 180, height: 72 };
    function Window_NameBox() { this.initialize(); }
    Window_NameBox.prototype = Object.create(Window_Base.prototype);
    Window_NameBox.prototype.constructor = Window_NameBox;
    var proto = Window_NameBox.prototype;
    proto.initialize = function() {
        Window_Base.call(this, 80, 36);
        this._parentWindow = parent;
    };
    proto.windowWidth = function() {
        this.resetFontSettings();
        return 20 + (mz ? this.textWidth(this._name) : this.textWidthEx(this._text));
    };
    proto.windowHeight = function() { return 36; };
    Window_Base.prototype.createContents = function() { this.contents = new Bitmap(this.width - 20, 36); };
    if (mz) {
        proto.setMessageWindow = function(win) { this._messageWindow = win; };
        proto.setName = function(name) { this._name = name; };
        proto.start = function() { this.updatePlacement(); this.createContents(); this.refresh(); };
        proto.updatePlacement = function() {
            this.width = this.windowWidth();
            this.x = this._messageWindow.x + this._messageWindow.width - this.width;
        };
        proto.refresh = function() { this.drawTextEx(this._name, 0, 0, this.contents.width); };
    } else {
        proto.textWidthEx = function(text) { return this.drawTextEx(text, 0, this.contents.height); };
        proto.refresh = function(text) {
            this._text = text;
            this.width = this.windowWidth();
            this.createContents();
            this.adjustPositionX();
            this.adjustPositionY();
            this.drawTextEx(this._text, 0, 0, this.contents.width);
        };
        proto.adjustPositionX = function() {
            this.x = this._parentWindow.x + (this._parentWindow.width - this.width) / 2;
        };
        proto.adjustPositionY = function() { this.y = this._parentWindow.y - this.windowHeight(); };
    }
    var methods = mz ?
        ["initialize", "setMessageWindow", "setName", "start", "updatePlacement",
            "windowWidth", "windowHeight", "refresh"] :
        ["initialize", "windowWidth", "windowHeight", "textWidthEx", "refresh",
            "adjustPositionX", "adjustPositionY"];
    var signature = 2166136261;
    var signatures = methods.map(function(name) {
        return Function.prototype.toString.call(proto[name]).replace(/\s/g, "");
    }).join("|");
    for (var i = 0; i < signatures.length; i++) {
        signature = Math.imul(signature ^ signatures.charCodeAt(i), 16777619);
    }
    var placement = mz ? "updatePlacement" : "adjustPositionX";
    function patchPlacement() {
        var prior = proto[placement];
        proto[placement] = function() { prior.call(this); this.x += 15; };
    }
    function nameBox(text) {
        var box = new Window_NameBox();
        if (mz) { box.setMessageWindow(parent); box.setName(text); box.start(); }
        else { box.refresh(text); }
        return box;
    }
`;

for (const mz of [false, true]) {
    const params = { backstop: JSON.stringify({ version: 1, patterns: [], exact: [
        ["Ira", "Captain Irene"], ["Ada", "Commander of the Northern Watch"],
    ] }) };
    const permitFixture = run => {
        const signature = run("(signature >>> 0).toString(16)");
        const stockSignature = mz ? "0x5ab34389" : "0xa081752e";
        return plugin.replace(stockSignature, "0x" + signature);
    };
    const stock = runtime(mz, params, nameBoxFixture, {}, permitFixture);
    assert.equal(stock('var n = nameBox("Ira"); n.width'), 150);
    assert.equal(stock(mz ? "n.x + n.width" : "n.x + n.width / 2"), mz ? 210 : 120);
    assert.equal(stock('nameBox("Ada").width'), 180, "the message window caps the width");
    assert.equal(stock("parent.width"), 180);
    assert.equal(stock('patchPlacement(); nameBox("Ira").width'), 50, "a later override disables widening");
    const custom = runtime(mz, params, nameBoxFixture + "patchPlacement();", {}, permitFixture);
    assert.equal(custom('nameBox("Ira").width'), 50, "a sizing or placement override keeps its layout");
}

for (const mz of [false, true]) {
    const exact = [
        ["Reprendre la partie", "Resume adventure"],
        ["Une lumière brille au loin.", "A light shines in the distance."],
        ["Vieux port balayé par le vent", "Old Windswept Harbor"],
        ["( Peintures trouvées 0 / 25 )", "( Paintings found 0 / 25 )"],
    ];
    const numeric = [[
        ["( Peintures trouvées ", 0, " / ", 1, " )"],
        ["( Paintings found ", 0, " / ", 1, " )"],
    ], [
        ["灯台：", 0, "階"],
        ["Lighthouse: floor ", 0, ""],
    ]];
    const patterns = [[["", 0, "の灯台が見えた。"], ["", 0, " could see the lighthouse."]]];
    const run = runtime(mz, { backstop: JSON.stringify({ version: 1, exact, patterns, numeric }) }, `
        var system = { continue: "Reprendre la partie" };
        var pluginTitle = "Reprendre la partie";
        var picture = { text: "Une lumière brille au loin.", bitmap: new Bitmap() };
        var scene = { area: "Vieux port balayé par le vent", hud: new Bitmap() };
        var gallery = { label: "( Peintures trouvées ", found: 4, total: 30, win: new Window_Base() };
        function state() {
            return JSON.stringify([byteState(), system, pluginTitle, picture.text, scene.area,
                gallery.label, gallery.found, gallery.total]);
        }
    `);
    const before = run("state()");
    assert.deepEqual(Array.from(run(`
        new Bitmap().drawText(pluginTitle, 0, 0, 440, 35);
        picture.bitmap.drawText(picture.text, 0, 0, 440, 35);
        scene.hud.drawText(scene.area, 0, 0, 440, 35);
        gallery.win.drawText(gallery.label + gallery.found + " / " + gallery.total + " )", 0, 0, 440);
        gallery.win.drawText(gallery.label + "unknown / " + gallery.total + " )", 0, 0, 440);
        gallery.win.drawText("灯台：11階", 0, 0, 440);
        gallery.win.drawText("灯台：x階", 0, 0, 440);
        gallery.win.drawText("Rinの灯台が見えた。", 0, 0, 440);
        drawn.map(function (call) { return call.text; });
    `)), [
        "Resume adventure",
        "A light shines in the distance.",
        "Old Windswept Harbor",
        "( Paintings found 4 / 30 )",
        "( Peintures trouvées unknown / 30 )",
        "Lighthouse: floor 11",
        "灯台：x階",
        "Rin could see the lighthouse.",
    ]);
    assert.equal(run("state()"), before, "translating a draw must leave script-visible state intact");
}

for (const mz of [false, true]) {
    const run = runtime(mz, { backstop });
    const before = run("byteState()");
    assert.equal(run('new Window_Base().drawTextEx("Runtime greeting", 0, 0, 350)'), 160);
    run('new Bitmap().drawText("Runtime greeting", 0, 0, 120, 24)');
    run('new Window_Base().drawText("Runtime greeting", 0, 0, 120)');
    assert.equal(run("drawn[drawn.length - 1].text"), "Hola");
    run("var popup = new Window_Message(); popup.startMessage(); popup.updateMessage();");
    assert.equal(run("popup._textState.text"), "Hola\n27 monedas ganadas");
    run("log.drawLineText(0)");
    check(run('drawn.filter(function(x) { return x.y === 0; }).map(function(x) { return x.text; }).join("").includes("42 objetos para Mira")'),
        "battle log uses display-only live slot order");
    assert.equal(run("readVariables"), 1);
    assert.equal(run("byteState()"), before);
    check(run('drawn.every(function(call) { return !call.text.includes("DO NOT"); })'),
        "a rich renderer's output and individual glyphs must bypass another substitution");

    const disabled = runtime(mz, { backstop: JSON.stringify({ version: 99, exact: [], patterns: [] }) });
    disabled('new Bitmap().drawText("Runtime greeting", 0, 0, 250, 24)');
    assert.equal(disabled("drawn[0].text"), "Runtime greeting");
    check(disabled('warnings[0].includes("unsupported table version")'));

    const wrap = runtime(mz);
    assert.equal(wrap('message.lines = ["Alpha beta gamma"]; var msg = new Window_Message(115, 72); msg.startMessage(); msg._textState.text'),
        "Alpha beta\ngamma");
    assert.equal(wrap("msg._textState._ttfUnwrapped"), "Alpha beta gamma");
    const rich = runtime(mz, {backstop: JSON.stringify({
        version: 1,
        exact: [["Turn ", "Gira"], ["left", "a la izquierda"], ["[left]", "[a la izquierda]"]],
        patterns: [],
    })});
    assert.equal(rich(`message.lines = [${JSON.stringify("Turn " + "\x1bC[2]left")}];
        var msg = new Window_Message(); msg.startMessage(); msg._textState._ttfUnwrapped`),
        "Gira \x1bC[2]a la izquierda");
    assert.equal(rich(`message.lines = [${JSON.stringify("\x1b![left]")}];
        var msg = new Window_Message(); msg.startMessage(); msg._textState._ttfUnwrapped`),
        "\x1b![a la izquierda]");
    const cjk = wrap('message.lines = ["東京（京都）大阪、奈良。"]; var msg = new Window_Message(68, 72); msg.startMessage(); msg._textState.text');
    check(cjk.includes("\n"), "ideographs should wrap without spaces");
    check(!/[（]\n|\n[）、。]/.test(cjk), "kinsoku punctuation bounds");
    const thai = wrap('message.lines = ["มากมากมากมากมาก"]; var msg = new Window_Message(68, 72); msg.startMessage(); msg._textState.text');
    check(thai.includes("\n"), "Thai without spaces should wrap");
    const thaiMarks = wrap('message.lines = ["กิกิกิกิกิกิ"]; var msg = new Window_Message(48, 72); msg.startMessage(); msg._textState.text');
    check(!/\nิ/.test(thaiMarks), "combining vowels stay with their grapheme");
    assert.equal(wrap('message.lines = ["한국어 자막 확인"]; var msg = new Window_Message(58, 72); msg.startMessage(); msg._textState.text'),
        "한국어\n자막 확인");
    assert.equal(wrap('message.lines = ["abcdefghijkl"]; var msg = new Window_Message(108, 72); msg.startMessage(); msg.contents.fontSize'),
        16, "an unbreakable word still shrinks");
    wrap('drawn.length = 0; new Window_Base(220, 72).drawTextEx("Alpha beta gamma", 0, 0, 105);');
    check(wrap("drawn.some(function(call) { return call.y > 0 && call.size === 20; })"),
        "rich text wraps at its supplied width before shrinking");

    const fixed = runtime(mz, {}, String.raw`
        function Game_Message() { this.clear(); }
        Game_Message.prototype.clear = function() { this.lines = []; };
        Game_Message.prototype.add = function(line) { this.lines.push(line); };
        var $gameMessage = message = new Game_Message();
        var $externMessage = { LineMax: 2 };
        function convertMessageCommandCore(dest, _, text, context, depth) {
            for (const line of text.split("\n")) {
                dest.push(line === ":page" ? {code:101} : {code:401, parameters:[line]});
            }
        }
        function Game_Interpreter(list) { this.list = list; this.index = 0; }
        Game_Interpreter.prototype.currentCommand = function() { return this.list[this.index]; };
        Game_Interpreter.prototype.command101 = function() {
            while (this.currentCommand()?.code === 401) {
                $gameMessage.add(this.currentCommand().parameters[0]);
                this.index++;
            }
            this.index++;
        };
        $externMessage.replaceCommand101 = Game_Interpreter.prototype.command101;
        var popupCount = 0;
        function alert() { popupCount++; }
        var DataManager = { createGameObjects: function() {
            if ($externMessage.replaceCommand101 !== Game_Interpreter.prototype.command101) {
                alert("command101 overridden");
            }
        } };
        var commands = [];
        var interpreter = new Game_Interpreter(commands);
        var fixedWindow = new Window_Message(115, 72);
    `);
    assert.equal(fixed("DataManager.createGameObjects(); popupCount"), 0,
        "the ExternMessage override warning stays closed on new game and load");
    fixed('convertMessageCommandCore(commands, null, "Alpha beta gamma\\nFirst page\\n:page\\nSecond page only", {}, 1)');
    assert.equal(fixed('interpreter.command101(); fixedWindow.startMessage(); fixedWindow._textState.text'),
        "Alpha beta gamma\nFirst page");
    check(fixed('fixedWindow.contents.fontSize < 20'), "fixed CSV pages shrink instead of wrapping");
    assert.equal(fixed('$gameMessage.clear(); interpreter.command101(); fixedWindow.startMessage(); fixedWindow._textState.text'),
        "Second page only");
    assert.equal(fixed('$gameMessage.clear(); $gameMessage.add("Alpha beta gamma"); fixedWindow.startMessage(); fixedWindow._textState.text'),
        "Alpha beta\ngamma");

    const rtl = runtime(mz, { rtl: true });
    rtl('message.lines = ["سَلام 12 345 \\\\I[8]עברית \\\\C[2]فارسی"]; var msg = new Window_Message(440, 72); msg.startMessage(); msg.updateMessage()');
    check(rtl("drawn[0].text.includes('12 345')"), "mixed numbers remain in logical order in a shaped run");
    assert.equal(rtl("drawn[0].direction"), "rtl");
    assert.equal(rtl("drawn[0].x + drawn[0].ink"), 432);
    assert.equal(rtl("controls[0][0]"), 8);
    check(rtl("controls[0][1] < drawn[0].x"), "icon follows the run in RTL coordinates");
    assert.equal(rtl('controls[1]'), "\x1bC[2]");
    check(rtl('drawn.some(function(call) { return call.text.includes("فارسی"); })'));
    assert.equal(rtl("msg.contents.context.direction"), "ltr");
}

const learned = runtime(false);
learned(`
    function Window_Status() { Window_Base.call(this, 600, 140); }
    Window_Status.prototype = Object.create(Window_Base.prototype);
    Window_Status.prototype.constructor = Window_Status;
    var win = new Window_Status();
    win.drawText(79, 280, 0, -80, "right");
    win.drawTextEx("This cell label is very long", 0, 0);
    win.drawTextEx("This profile is uncapped", 0, 70);
`);
assert.equal(learned("__tfitStats.events[0].kind"), "textEx learned");
assert.equal(learned("__tfitStats.events.length"), 1);
check(learned("drawn.filter(function(call) { return call.y === 0; }).slice(1).every(function(call) { return call.x + call.ink <= 176; })"),
    "the learned label ends before its companion value");
check(learned("drawn.filter(function(call) { return call.y === 70; }).every(function(call) { return call.size === 20; })"));

const windowLayouts = runtime(false);
windowLayouts(`
    var a = new Window_Base(400, 100);
    var b = new Window_Base(400, 100);
    a.drawText("1", 120, 0, 20, "right");
    b.drawText("2", 280, 0, 20, "right");
    var first = drawn.length;
    b.drawTextEx("A longer cell label", 0, 0);
`);
check(windowLayouts("drawn.slice(first).every(call => call.size === 20)"),
    "an instance uses its own companion edge when another window has a narrower row");

for (const mz of [false, true]) {
    const boundedLabels = runtime(mz);
    boundedLabels(`
        var win = new Window_Base(200, 100);
        win.innerWidth = 120;
        win.contents.fontSize = 32;
        win.drawText("Amber quartz", 0, 0, 36, "center");
        win.drawText("ABCDEFGHIJ", 0, 36, 50);
        win.drawText("ABCDEFGHIJK", 5, 60, 200, "right");
        var retainedSize = win.contents.fontSize;
    `);
    assert.equal(boundedLabels("drawn.map(call => call.text).join('|')"),
        "Amber|quartz|ABCDEFGHIJ|ABCDEFGHIJK");
    assert.equal(boundedLabels("drawn[0].size"), 8);
    assert.equal(boundedLabels("drawn[1].y"), 18);
    assert.equal(boundedLabels("drawn[1].align"), "center");
    assert.equal(boundedLabels("drawn[2].size"), 10, "shrink a fitting single line without squeezing");
    assert.equal(boundedLabels("drawn[3].x + drawn[3].width"), 120, "respect the fixed visible contents width");
    assert.equal(boundedLabels("retainedSize"), 32);

    const wordFallback = runtime(mz, { minFontSize: 12 });
    wordFallback(`
        var win = new Window_Base(200, 100);
        win.contents.fontSize = 32;
        win.drawText("ABC\\u0301DEFGHIJ", 0, 0, 34);
        win.drawText("1234567890", 0, 36, 34);
    `);
    assert.equal(wordFallback("drawn.map(call => call.text).join('|')"),
        "ABC\u0301DE|FGHIJ|1234567890", "long words can wrap without splitting marks or numeric values");
    assert.equal(wordFallback("drawn[1].size"), 12);

    const canvasMetrics = runtime(mz, { minFontSize: 12 }, `
        Bitmap.prototype.measureTextWidth = function() { return 20; };
        Bitmap.prototype._makeFontNameText = function() { return this.fontSize + "px fixture"; };
        var win = new Window_Base(90, 36);
        var context = win.contents.context;
        context.save = function() {};
        context.restore = function() {};
        context.measureText = function(text) {
            var width = parseFloat(this.font) * text.length / 2;
            return {width: width, actualBoundingBoxRight: width + 2};
        };
    `);
    canvasMetrics('win.drawText("ABCDEFGHIJK", 0, 0, 70)');
    assert.equal(canvasMetrics("drawn[0].size"), 12,
        "fit to the canvas font even when a plugin caches a smaller advance");

    const aliasFont = runtime(mz, {}, `
        var draw = Bitmap.prototype.drawText;
        Bitmap.prototype.drawText = function() {
            draw.apply(this, arguments);
            this.fontSize = 18;
        };
    `);
    assert.equal(aliasFont(`
        var win = new Window_Base(200, 100);
        win.drawText("Short", 0, 0, 180);
        win.contents.fontSize;
    `), 18, "a draw that needs no fit keeps its original alias behavior");

    const richFloor = runtime(mz, { minFontSize: 12 });
    richFloor(`
        var win = new Window_Base(100, 24);
        win.drawTextEx("ABCDEFGHIJKLMNOPQRST", 0, 0, 100);
    `);
    check(richFloor("drawn.every(call => call.size === 12 && call.width === call.ink * 0.85 && call.clip[2] === 100)"),
        "rich text reaches the configured font floor, then squeezes to the measured limit and clips");

    const minimum = runtime(mz);
    minimum(`
        var bitmap = new Bitmap(140, 80);
        bitmap.drawText("ABCDEFGHIJKLMNOPQRST", 10, 0, 40, 12, "right");
        bitmap.drawText("Next", 0, 20, 80, 12);
    `);
    assert.equal(minimum("drawn[0].size"), 8);
    assert.equal(minimum("drawn[0].text"), "ABCDEFGHIJKLMNOPQRST");
    assert.equal(minimum("drawn[0].width"), 80, "8 px glyphs retain their full width");
    assert.equal(minimum("drawn[0].clip.join(',')"), "10,0,40,80");
    assert.equal(minimum("drawn[0].x + drawn[0].width"), 50, "clipping preserves the right anchor");
    assert.equal(minimum("drawn[1].clip"), undefined, "the next draw uses the original canvas state");

    const managedSqueeze = runtime(mz, { minFontSize: 13 });
    managedSqueeze(`
        var bitmap = new Bitmap(140, 80);
        bitmap.drawText("ABCDEFGHIJ", 0, 0, 70, 14);
        bitmap.drawText("ABCDEFGHIJ", 0, 0, 60, 14);
        bitmap.drawText("ABCDEFGHIJ", 10, 20, 45, 14, "center");
        bitmap.drawText("АБВГДЕЖЗИК", 0, 40, 45, 14);
        bitmap.drawText("回復時装備進行冒険録", 0, 60, 45, 14);
    `);
    assert.equal(managedSqueeze("drawn[0].size"), 14, "reduce font size before squeezing");
    assert.equal(managedSqueeze("drawn[0].ink"), 70);
    assert.equal(managedSqueeze("drawn[1].size"), 13);
    assert.equal(managedSqueeze("drawn[1].width"), 60, "squeeze only as much as the cell needs");
    assert.equal(managedSqueeze("drawn[1].clip"), undefined);
    assert.equal(managedSqueeze("drawn[2].width"), 65 * 0.85, "13 px Latin uses the 12 px limit");
    assert.equal(managedSqueeze("drawn[2].clip[2]"), 45);
    assert.equal(managedSqueeze("drawn[2].x + drawn[2].width / 2"), 32.5, "preserve the centre anchor");
    assert.equal(managedSqueeze("drawn[3].width"), 65 * 0.90, "Cyrillic uses its own limit");
    assert.equal(managedSqueeze("drawn[4].width"), 65, "13 px CJK keeps full width");

    // MV and MZ windows keep contents behind an accessor on Window.prototype.
    // Measuring rich text must not swap the measuring proxy into the real
    // window, or every later plain draw there skips fitting.
    const accessor = runtime(mz, {}, `
        function Window_Sprited(w, h) { this._contentsSprite = { bitmap: new Bitmap(w, h) }; }
        Window_Sprited.prototype = Object.create(Window_Base.prototype);
        Window_Sprited.prototype.constructor = Window_Sprited;
        Object.defineProperty(Window_Sprited.prototype, "contents", {
            get: function() { return this._contentsSprite.bitmap; },
            set: function(value) { this._contentsSprite.bitmap = value; },
            configurable: true
        });
    `);
    accessor(`
        var win = new Window_Sprited(300, 72);
        var original = win.contents;
        win.drawTextEx("A nickname wider than its cell", 0, 0, 120);
        drawn.length = 0;
        win.drawText("Status label", 0, 36, 40);
    `);
    check(accessor("win.contents === original"), "the real window keeps its own bitmap");
    assert.equal(accessor("drawn[0].size"), 8, "a plain draw after rich text still fits");

    const diagnostics = runtime(mz, {}, `
        var incidents = [];
        var RPGMrtObserve = {
            overflowActive: function() { return true; },
            recordOverflow: function(bitmap, record) { incidents.push(record); },
            recordCompanion: function() {},
        };
        Window_Base.prototype.createContents = function() { this.contents = new Bitmap(300, 72); };
        var win = new Window_Base();
        message.lines = ["One", "Two", "Three", "Four"];
        var msg = new Window_Message(120, 48);
        msg.contents.height = 0;
    `);
    diagnostics(`
        win.createContents();
        win.drawText("Marker wideword", 0, 0, 25);
        new Bitmap(300, 72).drawText("Marker clipped", 295, 24, 100, 24);
        win.contents.drawText(9, 0, 48, 80, 24, "right");
        win.contents.drawText(99, 150, 48, 80, 24, "right");
        win.drawTextEx("Marker long cell label", 0, 48);
        win.contents.drawText("Marker past the edge", 300, 0, 120, 24);
        win.drawText("Marker beyond the edge", 320, 24, 120);
        win.drawTextEx("Marker measured below", 0, 72);
        msg.startMessage();
    `);
    assert.equal(diagnostics("incidents[0].overflow.limits"), 35);
    assert.equal(diagnostics("incidents[0].size"), 8);
    assert.equal(diagnostics("incidents[0].overflow.right"), 0);
    check(diagnostics("incidents[1].overflow.right > 0"), "draw exceeds the bitmap edge");
    assert.equal(diagnostics("incidents[2].box[0]"), 66, "direct draws retain both right-aligned cells");
    check(diagnostics("incidents[2].overflow.limits > 0"), "minimum-size label clips in its cell");
    assert.equal(diagnostics("incidents[2].overflow.cell"), 0, "clipped ink stays clear of the value");
    assert.equal(diagnostics("incidents.length"), 3,
        "plain draws past the right edge, rich draws past the bottom edge and the zero-height bitmap from message start are not overflow");
    diagnostics("msg.contents.height = 48; msg.updateMessage()");
    assert.equal(diagnostics("incidents[3].overflow.lines"), 2);
    // YEP_MessageCore word wrap measures each word with
    // drawTextEx(word, 0, contents.height): invisible, not an overflow.
    diagnostics('msg.drawTextEx(" 10 Marker measured word", 0, msg.contents.height)');
    assert.equal(diagnostics("incidents.length"), 4, "a message window's off-contents measuring draw is not overflow");
    // A plain line drawn at y = contents.height (a plugin's own third help
    // line) is lost on screen and stays counted.
    diagnostics('win.contents.drawText("Marker third line", 0, 72, 120, 36)');
    assert.equal(diagnostics("incidents.length"), 5, "a plain draw below the contents is still overflow");
    check(diagnostics("incidents[4].overflow.bottom > 0"), "the plain below-edge draw counts as bottom overflow");
    assert.equal(diagnostics("incidents[4].t"), "Marker third line");
    diagnostics(`
        var staging = new Bitmap(300, 72);
        staging.width = staging.height = 0;
        staging.drawText("Marker staging draw", 10, 0, 100, 36);
    `);
    assert.equal(diagnostics("incidents.length"), 5, "empty staging canvases cannot clip visible ink");

    const rounded = runtime(mz, {}, `
        var stockMeasure = Bitmap.prototype.measureTextWidth;
        Bitmap.prototype.measureTextWidth = function(text) {
            return stockMeasure.call(this, text) + (this.fontSize === 15 ? 5 : 0);
        };
    `);
    rounded(`
        var win = new Window_Base(100, 72);
        win.drawText("Tenletters", 0, 0, 75);
        win.drawText("Fit the edge", 10, 30, 100, "right");
    `);
    assert.equal(rounded("drawn[0].size"), 14, "remeasure the rounded font size");
    assert.equal(rounded("drawn[1].x + drawn[1].width"), 100, "clamp anchored text to the bitmap edge");

    const configured = runtime(mz, { cellWidths: "Window_Base:130:20" }, `
        var win = new Window_Base(300, 72);
    `);
    configured('win.drawText(9, 0, 0, 80, "right"); win.drawTextEx("Marker long cell label", 0, 0)');
    assert.equal(configured("__tfitStats.events[0].kind"), "textEx cell");

    const help = runtime(mz, {}, `
        function Window_Help() { Window_Base.call(this, 135, 72); }
        Window_Help.prototype = Object.create(Window_Base.prototype);
        Window_Help.prototype.constructor = Window_Help;
    `);
    help('new Window_Help().drawTextEx("Alpha beta gamma", 0, 0)');
    check(help("drawn.some(function(call) { return call.y > 0 && call.size === 20; })"),
        "widthless help uses its multi-line contents");

    const paging = runtime(mz, {}, `
        Window_Message.prototype.needsNewPage = function() { return false; };
    `);
    paging(`
        message.lines = ["Alpha beta gamma"];
        var paged = new Window_Message(108, 30);
        paged.startMessage();
        paged._textState.y = 24;
        paged._textState.index = 10;
    `);
    check(paging("paged.needsNewPage(paged._textState)"), "extra visual lines use a new page");
    check(!paging("paged._textState.index = paged._textState.text.length; paged.needsNewPage(paged._textState)"),
        "the engine gets no trailing blank page");
    assert.equal(paging("message.lines[0]"), "Alpha beta gamma");

    if (mz) {
        const gauge = runtime(mz, {}, `
            function Sprite_Gauge() { this.bitmap = new Bitmap(128, 24); }
            Sprite_Gauge.prototype.drawLabel = function() {
                this.bitmap.drawText("Expanded status label", 1.5, 0, 128, 24, "left");
            };
        `);
        gauge("new Sprite_Gauge().drawLabel()");
        assert.equal(gauge("drawn[0].width"), 126.5, "reserve the gauge label's padded origin");
        check(gauge("drawn[0].x + drawn[0].ink <= 128"), "gauge label fits to the bitmap edge");

        const positioned = runtime(mz);
        positioned(`
            message.lines = [${JSON.stringify("\\PX[74]ABCD")}];
            var msg = new Window_Message(100, 72);
            msg.startMessage();
            msg.updateMessage();
        `);
        assert.equal(positioned("drawn[0].x"), 74, "position codes keep their authored coordinates");
        assert.equal(positioned("drawn[0].x + drawn[0].ink"), 100,
            "measure the width left after the absolute cursor move");
    }
}

console.log("TextFit runtime fixtures passed for MV and MZ.");

// The legacy NW.js font parser rejects OVERLAP_SIMPLE in static Noto Sans
// faces. Pin the packaged glyph flags without installing that old runtime.
for (const script of ["Latin", "Thai", "Arabic", "Hebrew"]) {
    const font = readFileSync(join(__dirname, "../assets/fonts", "RPGMrt" + script + ".ttf"));
    const tables = new Map();
    for (let i = 0; i < font.readUInt16BE(4); ++i) {
        const offset = 12 + i * 16;
        const tag = font.toString("ascii", offset, offset + 4);
        const start = font.readUInt32BE(offset + 8);
        tables.set(tag, font.subarray(start, start + font.readUInt32BE(offset + 12)));
    }
    const locations = tables.get("loca");
    const glyphs = tables.get("glyf");
    const longLocations = tables.get("head").readInt16BE(50) === 1;
    const offsetSize = longLocations ? 4 : 2;
    const glyphOffset = offset => longLocations ? locations.readUInt32BE(offset) : 2 * locations.readUInt16BE(offset);
    for (let i = 0; i < locations.length - offsetSize; i += offsetSize) {
        const start = glyphOffset(i);
        if (start === glyphOffset(i + offsetSize)) continue;
        const contours = glyphs.readInt16BE(start);
        if (contours <= 0) continue;
        const instructions = start + 10 + 2 * contours;
        const firstPointFlag = instructions + 2 + glyphs.readUInt16BE(instructions);
        assert.equal(glyphs[firstPointFlag] & 0x40, 0, script + " uses the legacy glyph flags");
    }
}

async function optionalFallbackFont() {
    const font = "RPGMrtLatin.ttf";
    for (const mz of [false, true]) {
        for (const state of ["valid", "late", "invalid", "missing"]) {
            const available = state === "valid" || state === "late";
            const run = runtime(mz, { font }, `
                var events = [];
                var registered = [];
                window.dispatchEvent = function(event) { events.push(event.type); };
                function Event(type) { this.type = type; }
                var document = { fonts: { add: function(face) { registered.push(face.name); } } };
                function Scene_Boot() {}
                Scene_Boot.prototype.isReady = function() { return true; };
                Bitmap.prototype._makeFontNameText = function() { return "20px Stock, sans-serif"; };
                var asset;
                function XMLHttpRequest() { asset = this; this.status = 0; }
                XMLHttpRequest.prototype.open = function(_, url) { this.url = url; };
                XMLHttpRequest.prototype.send = function() {};
                function FontFace(name, buffer) {
                    if (!(buffer instanceof ArrayBuffer)) throw Error("expected local font bytes");
                    this.name = name;
                }
                FontFace.prototype.load = function() {
                    return ${available} ? Promise.resolve(this) : Promise.reject(Error("invalid font"));
                };
            `);
            assert.equal(run("asset.url"), "js/plugins/rpgmrt-fonts/" + font);
            assert.equal(run("asset.responseType"), "arraybuffer");
            assert.equal(run("new Scene_Boot().isReady()"), false);
            if (state === "late") {
                run("var afterDeadline = Date.now() + 6000; Date.now = function() { return afterDeadline; };");
                assert.equal(run("new Scene_Boot().isReady()"), true);
            }
            run(state === "missing" ? "asset.onerror();" : "asset.response = new ArrayBuffer(4); asset.onload();");
            await new Promise(setImmediate);
            assert.equal(run("new Scene_Boot().isReady()"), true);
            assert.equal(run("registered.join()"), available ? "RPGMrtFallback" : "");
            assert.equal(run("new Bitmap()._makeFontNameText()"),
                available ? "20px Stock, RPGMrtFallback, sans-serif" : "20px Stock, sans-serif");
            assert.equal(run("events.length"), available ? 1 : 0);
            assert.equal(run("warnings.length"), available ? 0 : 1);
        }
    }
}
optionalFallbackFont().catch(error => {
    console.error(error);
    process.exitCode = 1;
});

// A real append-only file with an MZ stub whose source objects persist across
// polls. The engine is only asked to draw again when the test chooses to.
{
    const root = fs.mkdtempSync(join(tmpdir(), "rpgt-live-"));
    try {
        const table = join(root, "rpgmrt-live.jsonl");
        fs.writeFileSync(join(root, ".rpgmrt-source"), "");
        fs.mkdirSync(join(root, "www"));
        const offsets = [];
        let poll;
        let diagnostics = 0;
        let stopped = 0;
        let reportZeroInode = false;
        function identity(info) {
            if (reportZeroInode) info.dev = info.ino = 0;
            return info;
        }
        const run = runtime(true, {}, "window.__rpgmrtLiveTableError = report", {
            Buffer,
            process: { cwd: () => join(root, "www"), versions: {} },
            require(name) {
                if (name !== "fs") return require(name);
                return {
                    ...fs,
                    lstatSync: file => identity(fs.lstatSync(file)),
                    fstatSync: fd => identity(fs.fstatSync(fd)),
                    readSync(fd, buffer, start, count, offset) {
                        offsets.push(offset);
                        return fs.readSync(fd, buffer, start, count, offset);
                    },
                };
            },
            setInterval(callback, milliseconds) {
                assert.equal(milliseconds, 500);
                poll = callback;
                return 1;
            },
            clearInterval(id) {
                assert.equal(id, 1);
                stopped++;
            },
            report() { diagnostics++; },
        });
        const state = run("byteState()");
        run("var win = new Window_Base(); win.drawText(data.entries[0], 0, 0, 440)");
        assert.equal(run("drawn[0].text"), "Runtime greeting");
        const append = row => fs.appendFileSync(table, JSON.stringify(row) + "\n");
        append({ v: 1, exact: ["Runtime greeting", "Bonjour"] });
        const firstSize = fs.statSync(table).size;
        poll();
        assert.deepEqual(offsets, [0]);
        assert.equal(run("drawn.length"), 1, "polling must not force a redraw");
        run("win.drawText(data.entries[0], 0, 0, 440)");
        assert.equal(run("drawn[1].text"), "Bonjour");

        // A partial write is held until its newline, including split UTF-8.
        const row = Buffer.from(JSON.stringify({ v: 1, exact: ["Runtime greeting", "¡Hola!"] }) + "\n");
        const split = row.indexOf(0xc2) + 1;
        fs.appendFileSync(table, row.subarray(0, split));
        poll();
        assert.deepEqual(offsets, [0, firstSize]);
        assert.equal(diagnostics, 0);
        fs.appendFileSync(table, row.subarray(split));
        append({ v: 1, pattern: [["Mira found ", 0, " items"], ["Mira a trouvé ", 0, " objets"]] });
        append({ v: 1, numeric: [["Bells ", 0, " / ", 1, ""], ["Cloches ", 0, " sur ", 1, ""]] });
        poll();
        run("win.drawText(data.entries[0], 0, 0, 440); log.drawLineText(0)");
        assert.equal(run("drawn[2].text"), "¡Hola!");
        assert.equal(run("drawn[3].text"), "Mira a trouvé 42 objets");
        run('win.drawText("Bells 17 / 25", 0, 0, 440)');
        assert.equal(run("drawn[4].text"), "Cloches 17 sur 25");
        assert.equal(run("byteState()"), state);

        // Compaction atomically replaces the file while the reader is live.
        const replacement = table + ".tmp";
        fs.writeFileSync(replacement, JSON.stringify({
            v: 1, exact: ["Runtime greeting", "Salut"],
        }) + "\n");
        fs.renameSync(replacement, table);
        poll();
        assert.equal(offsets.at(-1), 0);
        assert.equal(diagnostics, 0);
        run("win.drawText(data.entries[0], 0, 0, 440); log.drawLineText(0)");
        assert.equal(run("drawn[5].text"), "Salut");
        assert.equal(run("drawn[6].text"), "Mira a trouvé 42 objets");

        // Some older runtimes cannot distinguish replacements by file ID.
        reportZeroInode = true;
        poll();
        append({ v: 1, exact: ["Another greeting", "Bonjour"] });
        poll();
        fs.writeFileSync(replacement, JSON.stringify({
            v: 1, exact: ["Runtime greeting", "Hola"],
        }) + "\n");
        fs.renameSync(replacement, table);
        poll();
        assert.equal(offsets.at(-1), 0);
        assert.equal(diagnostics, 0);
        run("win.drawText(data.entries[0], 0, 0, 440)");
        assert.equal(run("drawn[7].text"), "Hola");

        fs.appendFileSync(table, "{malformed}\n");
        assert.doesNotThrow(poll);
        assert.equal(diagnostics, 1);
        assert.equal(stopped, 1);
        assert.equal(run("byteState()"), state);
    } finally {
        fs.rmSync(root, { recursive: true, force: true });
    }
}

// Show Text uses one raw key per 401 parameter, even when the engine renders
// several parameters in one text state. Choice command names also stay raw.
for (const mz of [false, true]) {
    const root = fs.mkdtempSync(join(tmpdir(), "rpgt-rich-live-"));
    try {
        const table = join(root, "rpgmrt-live.jsonl");
        const one = ["\\C[2]\\N[1]はここにいる。", "\\C[2]\\N[1] is here."];
        const counter = ["残り：\\V[1]", "Remaining: \\V[1]"];
        const icon = ["\\I[3]\\C[2]ランタン\\C[0]", "\\I[3]\\C[2]Lantern\\C[0]"];
        const choice = ["\\C[2]続ける\\C[0]", "\\C[2]Continue\\C[0]"];
        const pluginCode = ["\\FS[22]\\PX[24]\\PY[12]\\Custom[flag]文字\\!",
            "\\FS[22]\\PX[24]\\PY[12]\\Custom[flag]Text\\!"];
        const rich = [one, counter, icon, choice, pluginCode, [one[1], "\\C[2]\\N[1] is elsewhere."]];
        fs.writeFileSync(join(root, ".rpgmrt-source"), "");
        let poll;
        let diagnostics = 0;
        const setup = [
            "function Game_Message() { this._texts = []; }",
            "Game_Message.prototype.add = function(text) { this._texts.push(text); };",
            'Game_Message.prototype.allText = function() { return this._texts.join("\\n"); };',
            "var $gameMessage = message = new Game_Message();",
            "var win = new Window_Message();",
            "function Window_ChoiceList() { Window_Base.call(this); this._list = []; }",
            "Window_ChoiceList.prototype = Object.create(Window_Base.prototype);",
            "Window_ChoiceList.prototype.constructor = Window_ChoiceList;",
            "Window_ChoiceList.prototype.setChoices = function(items) { this._list = items; };",
            "Window_ChoiceList.prototype.commandName = function(i) { return this._list[i]; };",
            "Window_ChoiceList.prototype.drawItem = function(i) { this.drawTextEx(this.commandName(i), 0, 0, 440); };",
            "if (mz) Window_ChoiceList.prototype.textSizeEx = function(text) { return this.textWidth(this.convertEscapeCharacters(text)); };",
            "var choices = new Window_ChoiceList();",
            "window.__rpgmrtLiveTableError = report;",
            String.raw`
                var NativeWeakSet = WeakSet;
                WeakSet = function() {
                    var set = new NativeWeakSet();
                    this.add = function(value) { set.add(value); };
                    this.has = function(value) {
                        if (value == null) throw new TypeError("Invalid value used in weak set");
                        return set.has(value);
                    };
                };
                var directCanvasDraws = [];
                function CanvasRenderingContext2D() {}
                CanvasRenderingContext2D.prototype.fillText = function(text) { directCanvasDraws.push(text); };
                CanvasRenderingContext2D.prototype.strokeText = CanvasRenderingContext2D.prototype.fillText;
                var directCanvas = new CanvasRenderingContext2D();
                function OverlayText() {}
                Object.defineProperty(OverlayText.prototype, "text", {
                    configurable: true, get: function() { return this._text; },
                    set: function(text) { this._text = text; }
                });
                function OverlayBitmapText() { this._font = { name: "Fixture" }; }
                Object.defineProperty(OverlayBitmapText.prototype, "text",
                    Object.getOwnPropertyDescriptor(OverlayText.prototype, "text"));
                var ascii = {};
                for (var i = 32; i < 127; i++) ascii[i] = {};
                OverlayBitmapText.fonts = { Fixture: { chars: ascii } };
                var PIXI = mz ? { Text: OverlayText, BitmapText: OverlayBitmapText } :
                    { Text: OverlayText, extras: { BitmapText: OverlayBitmapText } };
                var domMutations = [];
                var domCallback;
                var document = {};
                function MutationObserver(callback) { domCallback = callback; }
                MutationObserver.prototype.observe = function() {};
                MutationObserver.prototype.takeRecords = function() { return domMutations.splice(0); };
                function flushDom() { domCallback(domMutations.splice(0)); }
                var overlays = [];
                function paintOverlay(text) {
                    var pixi = new OverlayText();
                    var font = new OverlayBitmapText();
                    var dom = { nodeType: 3, parentElement: { tagName: "DIV" }, data: text };
                    directCanvas.fillText(text, 0, 16);
                    directCanvas.strokeText(text, 0, 16);
                    pixi.text = text;
                    font.text = text;
                    domMutations.push({ type: "childList", addedNodes: [dom] });
                    overlays.push({ pixi: pixi, font: font, dom: dom });
                }
                function paintFirstLine() {
                    paintOverlay(this._textState.text.split("\n")[0].replace(/\x1b[A-Z]+(?:\[[^\]]*\])?/g, ""));
                }
                var engineStart = Window_Message.prototype.startMessage;
                Window_Message.prototype.startMessage = function() {
                    engineStart.apply(this, arguments);
                    paintFirstLine.call(this);
                };
                var engineUpdate = Window_Message.prototype.updateMessage;
                Window_Message.prototype.updateMessage = function() {
                    if (!this._textState) return false;
                    engineUpdate.apply(this, arguments);
                    paintFirstLine.call(this);
                };
                function overlayResults() {
                    return JSON.stringify([directCanvasDraws,
                        overlays.map(function(overlay) { return [overlay.pixi._text, overlay.font._text, overlay.dom.data]; })]);
                }
                // What the game reads back from its own pixi texts.
                function overlayReads() {
                    return JSON.stringify(overlays.map(function(overlay) { return [overlay.pixi.text, overlay.font.text]; }));
                }
            `,
        ].join("\n");
        const environment = {
            Buffer, require, process: { cwd: () => root, versions: {} },
            setInterval(callback) { poll = callback; return 1; },
            clearInterval() {},
            report() { diagnostics++; },
        };
        const run = runtime(mz, {}, setup, environment);
        const push = rows => run(rows.map(row => "$gameMessage.add(" + JSON.stringify(row) + ");").join(""));
        const draw = () => run('drawn.length = controls.length = 0; win.startMessage(); win.updateMessage(); drawn.map(x => x.text).join("")');
        push([one[0]]);
        assert.equal(draw(), "Miraはここにいる。");
        const liveRows = rich.map(pair => ({ v: 1, rich: pair }));
        liveRows.push({ v: 1, exact: ["Runtime greeting", "Hello"] });
        liveRows.push({ v: 1, exact: ["Mira is here.", "DO NOT APPLY A SECOND TIME"] });
        liveRows.push({ v: 1, exact: ["Continue", "DO NOT REPLACE THE TRANSLATED CHOICE"] });
        fs.writeFileSync(table, liveRows.map(row => JSON.stringify(row)).join("\n") + "\n");
        poll();
        assert.equal(run("new Window_Message().updateMessage()"), false);
        run("domMutations.length = directCanvasDraws.length = overlays.length = 0;");
        assert.equal(draw(), "Mira is here.");
        run("flushDom();");
        assert.deepEqual(JSON.parse(run("overlayResults()")), [
            Array(4).fill("Mira is here."), Array.from({ length: 2 }, () => Array(3).fill("Mira is here.")),
        ]);
        run('directCanvasDraws.length = overlays.length = 0; paintOverlay("Mira is here."); flushDom();');
        assert.deepEqual(JSON.parse(run("overlayResults()")), [
            Array(2).fill("DO NOT APPLY A SECOND TIME"), [Array(3).fill("DO NOT APPLY A SECOND TIME")],
        ]);
        assert.deepEqual(JSON.parse(run("overlayReads()")), [Array(2).fill("Mira is here.")],
            "the game reads back the text it assigned");
        assert.equal(diagnostics, 0);
        assert.equal(run("$gameMessage.allText()"), one[0], "other engine callers still receive raw text");
        assert.equal(run("$gameMessage._texts.length"), 1);

        run("$gameMessage._texts = []");
        const page = [one[0], counter[0], icon[0], "Runtime greeting"];
        push(page);
        assert.equal(draw(), "Mira is here.Remaining: 27LanternHello");
        assert.equal(run("JSON.stringify(controls.map(x => Array.isArray(x) ? x[0] : x))"),
            JSON.stringify(["\x1bC[2]", 3, "\x1bC[2]", "\x1bC[0]"]));
        run("variables[1] = 42");
        assert.equal(draw(), "Mira is here.Remaining: 42LanternHello");
        assert.equal(run("JSON.stringify($gameMessage._texts)"), JSON.stringify(page));
        run("$gameMessage._texts = []");
        push([one[0], "\\C[2]Runtime greeting"]);
        assert.equal(draw(), "Mira is here.Hello", "unmatched lines keep the converted draw backstop");
        run("choices.setChoices(" + JSON.stringify([choice[0]]) + "); drawn.length = 0; choices.drawItem(0);");
        assert.equal(run('drawn.map(x => x.text).join("")'), "Continue");
        assert.equal(run("choices.commandName(0)"), choice[0]);
        if (mz) {
            assert.equal(run("choices.textSizeEx(choices.commandName(0))"),
                run("choices.textWidth(choices.convertEscapeCharacters(" + JSON.stringify(choice[1]) + "))"));
        }
        run("$gameMessage._texts = []");
        push([pluginCode[0]]);
        assert.equal(run("win.startMessage(); win._textState._ttfUnwrapped"),
            pluginCode[1].replace(/\\/g, "\x1b"));

        fs.appendFileSync(table, JSON.stringify({ v: 1, rich: [one[0], "\\C[3]\\N[1]Invalid."] }) + "\n");
        poll();
        assert.equal(diagnostics, 1, "a rich mapping must preserve the exact control tokens");

        // After injection, a fresh game session gets the already translated
        // data and the live table has been retired. Show the row exactly once.
        fs.unlinkSync(table);
        const rebuilt = runtime(mz, {}, setup, environment);
        const shown = rebuilt("$gameMessage.add(" + JSON.stringify(one[1]) +
            '); win.startMessage(); win.updateMessage(); drawn.map(x => x.text).join("")');
        assert.equal(shown, "Mira is here.");
    } finally {
        fs.rmSync(root, { recursive: true, force: true });
    }
}

// An unknown version at boot must never start the reload timer.
{
    const root = fs.mkdtempSync(join(tmpdir(), "rpgt-live-version-"));
    try {
        fs.writeFileSync(join(root, ".rpgmrt-source"), "");
        fs.writeFileSync(join(root, "rpgmrt-live.jsonl"), '{"v":2}\n');
        const run = runtime(true, { backstop }, "", {
            Buffer, require, process: { cwd: () => root, versions: {} },
            setInterval() { assert.fail("reload timer started for an unknown version"); },
        });
        assert.equal(run("warnings.length"), 1);
        run("new Window_Base().drawText(data.entries[0], 0, 0, 440)");
        assert.equal(run("drawn[0].text"), "Hola", "the existing table stays active");
    } finally {
        fs.rmSync(root, { recursive: true, force: true });
    }
}

// Older MV releases expose the Buffer constructor without the newer methods.
{
    const root = fs.mkdtempSync(join(tmpdir(), "rpgt-live-legacy-"));
    try {
        fs.writeFileSync(join(root, ".rpgmrt-source"), "");
        let poll;
        let diagnostics = 0;
        function LegacyBuffer(value, encoding) {
            return typeof value === "number" ? Buffer.alloc(value) : Buffer.from(value, encoding);
        }
        LegacyBuffer.concat = parts => {
            const joined = Buffer.concat(parts);
            joined.indexOf = undefined;
            return joined;
        };
        const run = runtime(false, {}, "window.__rpgmrtLiveTableError = report", {
            Buffer: LegacyBuffer,
            process: { cwd: () => root, versions: {} },
            require,
            setInterval(callback) { poll = callback; },
            report() { diagnostics++; },
        });
        assert.equal(diagnostics, 0);
        fs.writeFileSync(join(root, "rpgmrt-live.jsonl"),
            JSON.stringify({ v: 1, exact: ["Runtime greeting", "¡Hola!"] }) + "\n");
        poll();
        run("new Window_Base().drawText(data.entries[0], 0, 0, 440)");
        assert.equal(run("drawn[0].text"), "¡Hola!");
        assert.equal(diagnostics, 0);
    } finally {
        fs.rmSync(root, { recursive: true, force: true });
    }
}

// Play events: written only while RPGT's session file exists; the map on
// each load (and the current one when a session starts), and each authored
// line once while it has no live answer.
{
    const root = fs.mkdtempSync(join(tmpdir(), "rpgt-play-events-"));
    try {
        fs.writeFileSync(join(root, ".rpgmrt-source"), "");
        fs.mkdirSync(join(root, "www"));
        const events = join(root, "rpgmrt-events.jsonl");
        let tick;
        let livePoll;
        const setup = [
            "function Game_Message() { this._texts = []; this._choices = []; }",
            "Game_Message.prototype.add = function(text) { this._texts.push(text); };",
            'Game_Message.prototype.allText = function() { return this._texts.join("\\n"); };',
            "Game_Message.prototype.choices = function() { return this._choices; };",
            "var $gameMessage = new Game_Message();",
            "var mapId = 1; var $gameMap = { mapId: function() { return mapId; } };",
            "var loaded = 0, started = 0;",
            "function Scene_Map() {}",
            "Scene_Map.prototype.onMapLoaded = function() { loaded++; return 'loaded'; };",
            "function Window_ChoiceList() { Window_Base.call(this); }",
            "Window_ChoiceList.prototype = Object.create(Window_Base.prototype);",
            "Window_ChoiceList.prototype.start = function() { started++; };",
        ].join("\n");
        const run = runtime(true, {}, setup, {
            Buffer,
            require,
            process: { cwd: () => join(root, "www"), versions: {} },
            setInterval(callback) { livePoll = callback; return 1; },
            setTimeout(callback, milliseconds) {
                assert.equal(milliseconds, 2500);
                tick = callback;
            },
        });
        const rows = () => fs.readFileSync(events, "utf8").split("\n").filter(Boolean)
            .map(row => JSON.parse(row));

        // No session: the game runs as before and nothing is written.
        assert.equal(run("new Scene_Map().onMapLoaded()"), "loaded");
        run('$gameMessage.add("扉を開けた。"); $gameMessage.allText()');
        tick();
        assert.ok(!fs.existsSync(events), "no session, no file");

        // A session starts: report the map the player is already on.
        fs.writeFileSync(events, "");
        tick();
        assert.deepEqual(rows(), [{ v: 1, map: 1 }]);
        run("new Scene_Map().onMapLoaded()");
        run("mapId = 3; new Scene_Map().onMapLoaded()");
        assert.deepEqual(rows(), [{ v: 1, map: 1 }, { v: 1, map: 3 }], "transfers are immediate");
        assert.equal(run("loaded"), 3);

        // Untranslated lines once each; a line with a live answer is skipped.
        fs.writeFileSync(join(root, "rpgmrt-live.jsonl"),
            JSON.stringify({ v: 1, exact: ["翻訳済み", "Translated"] }) + "\n");
        livePoll();
        run('$gameMessage._texts = ["扉を開けた。", "翻訳済み"]');
        assert.equal(run("$gameMessage.allText()"), "扉を開けた。\n翻訳済み");
        run("$gameMessage.allText()");
        run('$gameMessage._choices = ["はい", "いいえ", "扉を開けた。"]; new Window_ChoiceList().start()');
        assert.equal(run("started"), 1);
        assert.equal(rows().length, 2, "lines wait for the next tick");
        tick();
        assert.deepEqual(rows().slice(2), [
            { v: 1, line: "扉を開けた。" }, { v: 1, line: "はい" }, { v: 1, line: "いいえ" },
        ]);
        run("$gameMessage.allText()");
        tick();
        assert.equal(rows().length, 5, "deduplicated");

        // The next session empties the file: report the map again and every
        // line that is still untranslated.
        fs.writeFileSync(events, "");
        tick();
        run("$gameMessage.allText()");
        tick();
        assert.deepEqual(rows(), [{ v: 1, map: 3 }, { v: 1, line: "扉を開けた。" }]);

        // The session ends: nothing is written and the file is not recreated.
        fs.rmSync(events);
        tick();
        run('mapId = 4; new Scene_Map().onMapLoaded(); $gameMessage._texts = ["新しい行"];');
        run("$gameMessage.allText()");
        tick();
        assert.ok(!fs.existsSync(events));
    } finally {
        fs.rmSync(root, { recursive: true, force: true });
    }
}

// Live redraw: text already on screen when its answer arrives. A
// message page the player stopped on, a help window, a status line drawn
// with drawTextEx, a choice list, a PIXI label and a plugin bitmap are drawn
// in the source language; one live-table poll later the windows show the
// answer without the player advancing, and what cannot be redrawn is
// reported as a play event.
for (const mz of [false, true]) {
    const root = fs.mkdtempSync(join(tmpdir(), "rpgt-live-redraw-"));
    try {
        fs.writeFileSync(join(root, ".rpgmrt-source"), "");
        const table = join(root, "rpgmrt-live.jsonl");
        const events = join(root, "rpgmrt-events.jsonl");
        fs.writeFileSync(events, "");
        let poll, tick;
        const setup = messageEngine + String.raw`
            // A text-sound plugin: one sound effect per character drawn.
            var AudioManager = { played: 0, playSe: function() { this.played++; } };
            var typeCharacter = Window_Message.prototype.processCharacter;
            Window_Message.prototype.processCharacter = function(state) {
                AudioManager.playSe({ name: "Cursor1" });
                return typeCharacter.apply(this, arguments);
            };

            function Window_Help() { Window_Base.call(this); this._text = ""; }
            Window_Help.prototype = Object.create(Window_Base.prototype);
            Window_Help.prototype.constructor = Window_Help;
            Window_Help.prototype.refresh = function() { marks.help = drawn.length; this.drawText(this._text, 0, 0, 400); };
            var help = new Window_Help();
            var drawTextOf = Window_Base.prototype.drawText;
            function Window_Status() { Window_Base.call(this); this._line = "\\C[2]ランタン\\C[0]を持っている"; }
            Window_Status.prototype = Object.create(Window_Base.prototype);
            Window_Status.prototype.constructor = Window_Status;
            Window_Status.prototype.refresh = function() { marks.status = drawn.length; this.drawTextEx(this._line, 0, 0, 400); };
            var status = new Window_Status();
            function Window_Plain() { Window_Base.call(this); }
            Window_Plain.prototype = Object.create(Window_Base.prototype);
            Window_Plain.prototype.constructor = Window_Plain;
            var plain = new Window_Plain();
            function Window_ChoiceList() { Window_Base.call(this); this.placed = 0; }
            Window_ChoiceList.prototype = Object.create(Window_Base.prototype);
            Window_ChoiceList.prototype.constructor = Window_ChoiceList;
            Window_ChoiceList.prototype.updatePlacement = function() { this.placed++; };
            Window_ChoiceList.prototype.createContents = function() {};
            Window_ChoiceList.prototype.refresh = function() {
                var self = this;
                marks.choices = drawn.length;
                $gameMessage.choices().forEach(function(choice, i) { self.drawTextEx(choice, 0, i * 24, 200); });
            };
            var choices = new Window_ChoiceList();
            function Label() {}
            Object.defineProperty(Label.prototype, "text", {
                configurable: true, get: function() { return this._text; },
                set: function(text) { this._text = text; }
            });
            var PIXI = { Text: Label };
            var label = new Label();
            var sprite = new Bitmap(200, 40);
            // Everything a window drew since its latest refresh.
            var marks = {};
            function last(window) {
                return drawn.slice(marks[window] || 0).filter(function(x) { return x.window === window; })
                    .map(function(x) { return x.text; }).join("");
            }
            help.contents.owner = "help"; status.contents.owner = "status";
            plain.contents.owner = "plain"; choices.contents.owner = "choices";
        `;
        const run = runtime(mz, {}, setup, {
            Buffer, require,
            process: { cwd: () => root, versions: {} },
            setInterval(callback) { poll = callback; return 1; },
            clearInterval() {},
            setTimeout(callback) { tick = callback; },
        });
        const say = (lines) => run("$gameMessage._texts = " + JSON.stringify(lines) +
            "; win.pause = false; win._waitCount = 0; win.startMessage(); type(); page()");

        // Untranslated: the player stops on a two-page message's first page.
        assert.equal(say(["扉の鍵を", "探してください。", "宿屋で休もう。"]), "扉の鍵を探してください。");
        assert.equal(run("win.pause"), true);
        run('help._text = "回復薬"; help.refresh(); status.refresh();' +
            'plain.drawText("古い地図", 0, 0, 200);' +
            '$gameMessage._choices = ["はい", "\\\\C[2]いいえ\\\\C[0]"]; choices.refresh();' +
            'label.text = "ランタン"; sprite.drawText("砂漠の風", 0, 0, 200, 40);');
        assert.equal(run('last("help")'), "回復薬");
        assert.equal(run('last("status")'), "ランタンを持っている");

        const append = (rows) => fs.appendFileSync(table,
            rows.map(row => JSON.stringify(row)).join("\n") + "\n");
        append([
            { v: 1, exact: ["扉の鍵を", "Look for"] },
            { v: 1, exact: ["探してください。", "the door key."] },
            { v: 1, exact: ["宿屋で休もう。", "Let's rest at the inn."] },
            { v: 1, exact: ["回復薬", "Potion"] },
            { v: 1, exact: ["はい", "Yes"] },
            { v: 1, rich: ["\\C[2]いいえ\\C[0]", "\\C[2]No\\C[0]"] },
            { v: 1, exact: ["ランタン", "Lantern"] },
            { v: 1, exact: ["古い地図", "Old map"] },
            { v: 1, exact: ["砂漠の風", "Desert wind"] },
        ]);
        const sounds = run("AudioManager.played");
        poll();
        assert.equal(run("AudioManager.played"), sounds, "the redraw plays no text sounds");
        assert.equal(run("AudioManager.playSe(); AudioManager.played"), sounds + 1, "sounds work again");
        // The page the player is on, at its pause, in the answer.
        assert.equal(run("page()"), "Look forthe door key.");
        assert.equal(run("win.pause"), true, "still waiting for the player");
        assert.equal(run("win._textState !== null"), true, "the second page is still ahead");
        assert.equal(run('last("help")'), "Potion");
        assert.equal(run('last("status")'), "Lanternを持っている", "drawTextEx spans redraw");
        assert.equal(run("choices.placed"), 1, "a choice box is placed again for a longer answer");
        assert.equal(run('last("choices")'), "YesNo");
        assert.equal(run("label._text"), "Lantern");
        assert.equal(run("label.text"), "ランタン", "the game reads back the text it assigned");
        // The player advances: the second page follows, translated.
        run("win.pause = false; win._waitCount = 0; type()");
        assert.equal(run("page()"), "Let's rest at the inn.");
        // A window without refresh and a plugin bitmap cannot be redrawn.
        tick();
        const stale = fs.readFileSync(events, "utf8").split("\n").filter(Boolean)
            .map(row => JSON.parse(row)).filter(row => row.stale);
        assert.deepEqual(stale, [
            { v: 1, stale: "古い地図", draw: "window Window_Plain" },
            { v: 1, stale: "砂漠の風", draw: "bitmap" },
        ]);

        // Partly translated: the text is complete and waits for input. A
        // later answer redraws it; a poll with nothing new redraws nothing.
        assert.equal(say(["井戸の水は冷たい。"]), "井戸の水は冷たい。");
        assert.equal(run("win._textState"), null);
        append([{ v: 1, exact: ["井戸の水は冷たい。", "The well water is cold."] }]);
        poll();
        assert.equal(run("page()"), "The well water is cold.");
        assert.equal(run("win._textState"), null, "the finished text stays finished");
        assert.equal(run("win.pause"), true);
        const count = run("drawn.length");
        append([{ v: 1, exact: ["無関係", "Unrelated"] }]);
        poll();
        assert.equal(run("drawn.length"), count, "nothing on screen changed");

        // Mid-typing the page is left alone; it is redrawn at the pause.
        run('$gameMessage._texts = ["鐘が鳴った。"]; win.pause = false; win._waitCount = 0;' +
            "win.startMessage(); win.update(); win.update();");
        assert.equal(run("page()"), "鐘が");
        append([{ v: 1, exact: ["鐘が鳴った。", "A bell rang."] }]);
        poll();
        assert.equal(run("page()"), "鐘が", "no redraw while typing");
        run("type()");
        run("win.update()");
        assert.equal(run("page()"), "A bell rang.");
        assert.equal(run("win.pause"), true);
    } finally {
        fs.rmSync(root, { recursive: true, force: true });
    }
}

// Load-time translation hands its live answers over directly: drawn rows
// through __rpgmrtLiveRows.apply, then a redraw. A forced redraw (the data
// in memory changed) refreshes every window on screen, also one whose
// drawn text has no row of its own.
for (const mz of [false, true]) {
    const root = fs.mkdtempSync(join(tmpdir(), "rpgt-live-file-"));
    try {
        fs.writeFileSync(join(root, ".rpgmrt-source"), "");
        const setup = messageEngine + String.raw`
            var $dataItems = [null, { name: "回復薬", description: "体力を回復する" }];
            function Window_ItemList() { Window_Base.call(this); }
            Window_ItemList.prototype = Object.create(Window_Base.prototype);
            Window_ItemList.prototype.constructor = Window_ItemList;
            Window_ItemList.prototype.refresh = function() {
                marks.list = drawn.length;
                this.drawText($dataItems[1].description, 0, 0, 400);
            };
            function Window_Help() { Window_Base.call(this); this._text = ""; }
            Window_Help.prototype = Object.create(Window_Base.prototype);
            Window_Help.prototype.constructor = Window_Help;
            Window_Help.prototype.refresh = function() { marks.help = drawn.length; this.drawText(this._text, 0, 0, 400); };
            var list = new Window_ItemList();
            var help = new Window_Help();
            var marks = {};
            function last(window) {
                return drawn.slice(marks[window] || 0).filter(function(x) { return x.window === window; })
                    .map(function(x) { return x.text; }).join("");
            }
            list.contents.owner = "list"; help.contents.owner = "help";
        `;
        const run = runtime(mz, {}, setup, {
            Buffer, require,
            process: { cwd: () => root, versions: {} },
            setInterval() { return 1; },
            clearInterval() {},
            setTimeout() {},
        });
        run('list.refresh(); help._text = "回復薬"; help.refresh();');
        assert.equal(run('last("list")'), "体力を回復する");
        assert.equal(run("typeof window.__rpgmrtLiveRows.apply"), "function");
        // A drawn row: the help window is stale and redrawn without force.
        run('window.__rpgmrtLiveRows.apply([{ v: 1, exact: ["回復薬", "Potion"] }, { v: 2 }]);' +
            "window.__rpgmrtLiveRows.redraw(false);");
        assert.equal(run('last("help")'), "Potion", "a bad row is skipped, the good one applied");
        assert.equal(run('last("list")'), "体力を回復する", "nothing stale in the list");
        // The data changed in memory (an operation applied live): only a
        // forced redraw shows it.
        run('$dataItems[1].description = "Restores health.";');
        run("window.__rpgmrtLiveRows.redraw(false);");
        assert.equal(run('last("list")'), "体力を回復する");
        run("window.__rpgmrtLiveRows.redraw(true);");
        assert.equal(run('last("list")'), "Restores health.");
    } finally {
        fs.rmSync(root, { recursive: true, force: true });
    }
}

// Live redraw with third-party message plugins: a backlog
// hooked on startMessage, a voice played through the plugin's own function,
// and a custom escape code with a side effect. A redraw shows the new text
// and nothing else: no backlog entry, no voice, no effect again. A page
// with the custom code is not redrawn and is reported instead.
for (const mz of [false, true]) {
    const root = fs.mkdtempSync(join(tmpdir(), "rpgt-live-plugins-"));
    try {
        fs.writeFileSync(join(root, ".rpgmrt-source"), "");
        const table = join(root, "rpgmrt-live.jsonl");
        const events = join(root, "rpgmrt-events.jsonl");
        fs.writeFileSync(events, "");
        let poll, tick;
        const setup = messageEngine + String.raw`
            var backlog = [], voices = [], effects = 0;
            var Voice = { play: function(name) { voices.push(name); } };
            var logStart = Window_Message.prototype.startMessage;
            Window_Message.prototype.startMessage = function() {
                backlog.push($gameMessage.allText());
                Voice.play("line" + backlog.length);
                return logStart.apply(this, arguments);
            };
            var voicePage = Window_Message.prototype.newPage;
            Window_Message.prototype.newPage = function(state) {
                Voice.play("page");
                return voicePage.apply(this, arguments);
            };
            // \SV[n]: a plugin code that turns on switch n when drawn.
            var drawCode = Window_Message.prototype.processCharacter;
            Window_Message.prototype.processCharacter = function(state) {
                var code = /^\x1bSV\[(\d+)\]/.exec(state.text.slice(state.index));
                if (code) { effects++; switches[code[1]] = true; state.index += code[0].length; return; }
                return drawCode.apply(this, arguments);
            };
        `;
        const run = runtime(mz, {}, setup, {
            Buffer, require,
            process: { cwd: () => root, versions: {} },
            setInterval(callback) { poll = callback; return 1; },
            clearInterval() {},
            setTimeout(callback) { tick = callback; },
        });
        tick();
        const say = (lines) => run("$gameMessage._texts = " + JSON.stringify(lines) +
            "; win.pause = false; win._waitCount = 0; win.startMessage(); type(); page()");
        const append = (rows) => fs.appendFileSync(table,
            rows.map(row => JSON.stringify(row)).join("\n") + "\n");
        const state = () => JSON.parse(run("JSON.stringify([backlog.length, voices.length, effects])"));

        // A plain page switches to the answer; the plugins see nothing.
        assert.equal(say(["扉の鍵を探してください。"]), "扉の鍵を探してください。");
        const before = state();
        assert.deepEqual(before, [1, 2, 0]);
        append([{ v: 1, exact: ["扉の鍵を探してください。", "Please look for the door key."] }]);
        poll();
        assert.equal(run("page()"), "Please look for the door key.");
        assert.deepEqual(state(), before, "no backlog entry, no voice again");
        assert.equal(run("win._textState"), null);
        assert.equal(run("win.pause"), true);

        // A page with the plugin code is left as drawn and reported.
        assert.equal(say(["\\SV[7]鐘が鳴った。"]), "鐘が鳴った。");
        const coded = state();
        assert.deepEqual(coded.slice(0, 2), [2, 4]);
        assert.ok(coded[2] > 0, "the code ran when the page was shown");
        run("switches[7] = false");
        append([{ v: 1, exact: ["鐘が鳴った。", "A bell rang."] }]);
        poll();
        assert.equal(run("page()"), "鐘が鳴った。", "the coded page is not redrawn");
        assert.deepEqual(state(), coded, "the code's effect does not run again");
        assert.equal(run("switches[7]"), false);
        tick();
        const stale = fs.readFileSync(events, "utf8").split("\n").filter(Boolean)
            .map(row => JSON.parse(row)).filter(row => row.stale);
        assert.deepEqual(stale, [{ v: 1, stale: "\\SV[7]鐘が鳴った。", draw: "window Window_Message" }]);
        // A later poll does not report it again.
        append([{ v: 1, exact: ["無関係", "Unrelated"] }]);
        poll();
        tick();
        assert.equal(fs.readFileSync(events, "utf8").split("\n").filter(row => row.includes("stale")).length, 1);

        const source = "\\C[2]窓を開けてください。";
        const answer = "Please open the window.";
        append([{ v: 1, rich: [source, "\\C[2]" + answer] }]);
        poll();
        assert.equal(say([source]), answer);
        assert.equal(run("backlog[backlog.length - 1]"), source,
            "a startMessage plugin reads the authored line even with a live answer");
    } finally {
        fs.rmSync(root, { recursive: true, force: true });
    }
}
// A database name a script compares stays in
// the source language in the data. The backstop's exact row draws it
// translated in a menu, while the script's comparison still matches.
for (const mz of [false, true]) {
    const run = runtime(mz, { backstop: JSON.stringify({ version: 1, patterns: [],
        exact: [["Brass Key", "Llave de latón"]] }) }, `
        var $dataItems = [null, { name: "Brass Key", iconIndex: 0 }];
        function Window_ItemList() { Window_Base.call(this, 400, 48); }
        Window_ItemList.prototype = Object.create(Window_Base.prototype);
        Window_ItemList.prototype.constructor = Window_ItemList;
        Window_ItemList.prototype.drawItemName = function(item, x, y, width) {
            this.drawText(item.name, x + 36, y, width - 36);
        };
    `);
    run("drawn.length = 0; new Window_ItemList().drawItemName($dataItems[1], 0, 0, 312)");
    assert.equal(run("drawn[drawn.length - 1].text"), "Llave de latón", "the menu draws the answer");
    assert.equal(run("eval(\"$dataItems[1].name=='Brass Key'\")"), true,
        "the conditional-branch script still matches the data value");
    assert.equal(run("$dataItems[1].name"), "Brass Key");
}
console.log("TextFit backstop keeps compared database names for MV and MZ.");

// The name-entry screen of a Japanese game
// played into English. The core's Window_NameInput draws its page and OK
// commands from its own tables (the same in MV and MZ); the backstop's engine
// terms draw them in the core's English words, only in that window, and the
// character tables stay as they are.
for (const mz of [false, true]) {
    const terms = { "Window_NameInput": [["カナ", "Page"], ["英数", "Page"], ["かな", "Page"], ["決定", "OK"]] };
    const run = runtime(mz, { backstop: JSON.stringify({ version: 1, patterns: [],
        exact: [], windows: terms }) }, `
        var $gameSystem = { isJapanese: function() { return true; }, isRussian: function() { return false; } };
        var pad = function(last) { var row = []; for (var i = 0; i < 88; i++) { row.push("あ"); } return row.concat(last); };
        function Window_NameInput() { Window_Base.call(this, 480, 400); this._page = 0; this._index = 0; }
        Window_NameInput.prototype = Object.create(Window_Base.prototype);
        Window_NameInput.prototype.constructor = Window_NameInput;
        Window_NameInput.JAPAN1 = pad(["カナ", "決定"]);
        Window_NameInput.JAPAN2 = pad(["英数", "決定"]);
        Window_NameInput.JAPAN3 = pad(["かな", "決定"]);
        Window_NameInput.prototype.table = function() {
            return [Window_NameInput.JAPAN1, Window_NameInput.JAPAN2, Window_NameInput.JAPAN3];
        };
        Window_NameInput.prototype.drawItem = function(index) {
            var character = this.table()[this._page][index];
            this.drawText(character, (index % 10) * 42, 0, 42, "center");
        };
        Window_NameInput.prototype.refresh = function() {
            for (var i = 0; i < 90; i++) { this.drawItem(i); }
        };
        // A plugin that subclasses the core window keeps the rows.
        function Window_PluginNameInput() { Window_NameInput.call(this); }
        Window_PluginNameInput.prototype = Object.create(Window_NameInput.prototype);
        Window_PluginNameInput.prototype.constructor = Window_PluginNameInput;
        function Window_Help() { Window_Base.call(this, 400, 48); }
        Window_Help.prototype = Object.create(Window_Base.prototype);
        Window_Help.prototype.constructor = Window_Help;
    `);
    const page = n => run(`drawn.length = 0; var w = new Window_NameInput(); w._page = ${n}; w.refresh();
        JSON.stringify([drawn[0].text, drawn[88].text, drawn[89].text])`);
    assert.deepEqual(JSON.parse(page(0)), ["あ", "Page", "OK"], "page 1 commands in English");
    assert.deepEqual(JSON.parse(page(1)), ["あ", "Page", "OK"], "page 2 commands in English");
    assert.deepEqual(JSON.parse(page(2)), ["あ", "Page", "OK"], "page 3 commands in English");
    assert.equal(run("Window_NameInput.JAPAN1[88] + Window_NameInput.JAPAN1[89]"), "カナ決定",
        "the core's tables are not changed");
    run("drawn.length = 0; new Window_PluginNameInput().drawItem(89)");
    assert.equal(run("drawn[0].text"), "OK", "a subclass of the core window");
    run("drawn.length = 0; new Window_Help().drawText('カナ', 0, 0, 200)");
    assert.equal(run("drawn[0].text"), "カナ", "another window keeps its own word");
}
// A malformed engine-term table disables only the engine terms.
{
    const run = runtime(true, { backstop: JSON.stringify({ version: 1, patterns: [],
        exact: [["決定", "Decide"]], windows: { "Window_NameInput": [["カナ"]] } }) });
    assert.ok(run("warnings.some(w => /engine terms disabled/.test(w))"));
    run("drawn.length = 0; new Window_Base(200, 48).drawText('決定', 0, 0, 200)");
    assert.equal(run("drawn[0].text"), "Decide", "the rest of the backstop still applies");
}
console.log("TextFit draws the name-entry commands in English for MV and MZ.");

// An MZ message page whose first line sets
// its own size and x position. The fit scales the authored \FS with the page
// and measures against the width left after \PX, down to the 8 px floor.
{
    const run = runtime(true, {}, `
        var incidents = [];
        var RPGMrtObserve = {
            overflowActive: function() { return true; },
            recordOverflow: function(bitmap, record) { incidents.push(record); },
            recordCompanion: function() {},
        };
        var first = "${"A".repeat(10)} ${"b".repeat(80)}";
        var second = "${"c".repeat(40)} ${"d".repeat(35)}";
        message.lines = ["\\\\FS[22]\\\\PY[55]\\\\PX[165]" + first, second];
    `);
    run(`
        var msg = new Window_Message(784, 144);
        msg.startMessage();
        msg.updateMessage();
        var inked = drawn.filter(function(d) { return d.text.trim(); });
    `);
    assert.equal(run("first.length"), 91);
    assert.equal(run("second.length"), 76);
    assert.equal(run("incidents.length"), 0, "no overflow: " + run("JSON.stringify(incidents)"));
    const sizes = run("inked.map(function(d) { return d.size; })");
    check(sizes.length >= 2 && sizes.every(size => size >= 8 && size < 22), "shrunk, at or above the floor: " + sizes);
    const right = run("Math.max.apply(null, inked.map(function(d) { return d.x + d.ink; }))");
    check(right <= 784, "every line ends inside the window: " + right);
    assert.equal(run("inked[0].x"), 165, "the authored x position is kept");
    assert.equal(run("inked.map(function(d) { return d.text; }).join('')").replace(/\s/g, ""),
        run("(first + second)").replace(/\s/g, ""), "no text is shortened");
}
console.log("TextFit fits an MZ message page with its own font size and x position.");

// Auto fix answers fit like injected text. NRP_MessageWindow
// (public, MZ) resizes the message contents to the whole window, so the
// bitmap is wider and taller than the inner area the frame shows. A page
// drawn in Japanese, a menu label and a help window get much longer
// English answers through the live table: each fits what the player sees,
// at or above the 8 px floor, with no word dropped.
for (const mz of [false, true]) {
    const root = fs.mkdtempSync(join(tmpdir(), "rpgt-live-fit-"));
    try {
        fs.writeFileSync(join(root, ".rpgmrt-source"), "");
        const table = join(root, "rpgmrt-live.jsonl");
        let poll;
        const run = runtime(mz, {}, messageEngine + String.raw`
            Window_Base.prototype.resetFontSettings = function() { this.contents.fontSize = 26; };
            Window_Base.prototype.standardFontSize = function() { return 26; };
            Window_Message.prototype.newLineX = function() { return 4; };
            // NRP_MessageWindow: contents.resize(this.width, this.height).
            pageLines = 3;
            win.contents.width = 816; win.contents.height = 130;
            win.innerWidth = 792; win.innerHeight = 106;
            function Window_Help() { Window_Base.call(this, 816, 72); this.innerWidth = 792; this.innerHeight = 72; this._text = ""; }
            Window_Help.prototype = Object.create(Window_Base.prototype);
            Window_Help.prototype.constructor = Window_Help;
            Window_Help.prototype.refresh = function() { marks.help = drawn.length; this.drawTextEx(this._text, 4, 0, 812); };
            var help = new Window_Help();
            function Window_ItemList() { Window_Base.call(this, 240, 36); this.innerWidth = 240; this.innerHeight = 36; }
            Window_ItemList.prototype = Object.create(Window_Base.prototype);
            Window_ItemList.prototype.constructor = Window_ItemList;
            Window_ItemList.prototype.refresh = function() { marks.item = drawn.length; this.drawText("回復薬", 0, 0, 200); };
            var item = new Window_ItemList();
            help.contents.owner = "help"; item.contents.owner = "item";
            var marks = {};
            function since(window) {
                return drawn.slice(marks[window] || 0).filter(function(x) { return x.window === window && x.text.trim(); });
            }
            function messageDraws() {
                return drawn.slice(pages[pages.length - 1]).filter(function(x) { return x.window === "message" && x.text.trim(); });
            }
        `, {
            Buffer, require,
            process: { cwd: () => root, versions: {} },
            setInterval(callback) { poll = callback; return 1; },
            clearInterval() {},
            setTimeout() {},
        });
        const source = ["扉の鍵を探してください。", "宿屋で休もう。"];
        // The first line wraps 2 px inside the bitmap but 18 px past the frame.
        const answer = ["abcd ".repeat(12) + "ab and then the rest of the sentence goes on",
            "past the well and the inn, where the innkeeper lost it."];
        run("$gameMessage._texts = " + JSON.stringify(source) + "; win.startMessage(); type();");
        run('help._text = "回復薬の説明"; help.refresh(); item.refresh();');
        assert.equal(run("page()"), source.join(""));
        fs.appendFileSync(table, [
            { v: 1, exact: [source[0], answer[0]] },
            { v: 1, exact: [source[1], answer[1]] },
            { v: 1, exact: ["回復薬", "Potion of Greater Restoration"] },
            { v: 1, exact: ["回復薬の説明", "Restores a large amount of HP to one ally. " +
                "It can be used in battle and on the map, any number of times."] },
        ].map(row => JSON.stringify(row)).join("\n") + "\n");
        poll();

        // The message page redrawn live.
        assert.equal(run("page()").replace(/\s/g, ""), answer.join("").replace(/\s/g, ""),
            "the whole answer is drawn");
        const page = JSON.parse(run("JSON.stringify(messageDraws())"));
        const pageRight = Math.max(...page.map(d => d.x + d.ink));
        const pageBottom = Math.max(...page.map(d => d.y + d.size + 4));
        check(pageRight <= 792, "the redrawn page ends inside the frame: " + pageRight);
        check(pageBottom <= 106, "the redrawn page stays above the frame: " + pageBottom);
        check(page.every(d => d.size >= 8), "at or above the floor");

        // A page shown after its answer arrived takes the same fit.
        run("win.pause = false; win._waitCount = 0; win.startMessage(); type();");
        const shown = JSON.parse(run("JSON.stringify(messageDraws())"));
        check(Math.max(...shown.map(d => d.x + d.ink)) <= 792, "a new page fits the frame");

        // A label substituted at draw time, in its refreshed window.
        const label = JSON.parse(run('JSON.stringify(since("item"))'));
        assert.equal(label.map(d => d.text).join(""), "Potion of Greater Restoration");
        check(label.every(d => d.size >= 8), "label at or above the floor");
        check(label.every(d => {
            const painted = d.clip ? d.clip[0] + d.clip[2] : d.x + Math.min(d.ink, d.width);
            return painted <= 200 && (d.clip || d.ink <= d.width || d.width >= d.ink * 0.5);
        }), "the label fits its cell: " + JSON.stringify(label));

        // The help window redrawn for its answer wraps inside its frame.
        const helpDraws = JSON.parse(run('JSON.stringify(since("help"))'));
        assert.equal(helpDraws.map(d => d.text).join("").replace(/\s/g, ""),
            ("Restores a large amount of HP to one ally. " +
             "It can be used in battle and on the map, any number of times.").replace(/\s/g, ""));
        const helpRight = Math.max(...helpDraws.map(d => d.x + d.ink));
        check(helpRight <= 792, "the help text ends inside the frame: " + helpRight);
        check(Math.max(...helpDraws.map(d => d.y + d.size + 4)) <= 72, "the help text stays in its box");
        check(helpDraws.every(d => d.size >= 8), "help at or above the floor");

        // MessageAlignCenter (public, MZ): \AC centres its line in the inner
        // width. A centred live answer still ends inside the frame.
        run(String.raw`
            var centreCharacter = Window_Message.prototype.processCharacter;
            Window_Message.prototype.processCharacter = function(state) {
                if (state.text.slice(state.index, state.index + 3) === "\x1bAC") {
                    state.index += 3;
                    if (state.drawing !== false) {
                        var line = state.text.slice(state.index).split("\n")[0].replace(/\x1b[A-Z]+(\[\d+\])?/g, "");
                        var start = state.startX !== undefined ? state.startX : state.left;
                        state.x += (this.innerWidth - this.textWidth(line) - start) / 2;
                    }
                    return;
                }
                return centreCharacter.apply(this, arguments);
            };
        `);
        const centred = ["\\AC中央の看板を読んだ。"];
        // A letter after the code would extend its name, so the answer opens with a dash.
        const centredAnswer = ["\\AC- You read the sign in the middle of the square, " +
            "beside the fountain -"];
        fs.appendFileSync(table, JSON.stringify({ v: 1, rich: [centred[0], centredAnswer[0]] }) + "\n");
        poll();
        run("$gameMessage._texts = " + JSON.stringify(centred) +
            "; win.pause = false; win._waitCount = 0; win.startMessage(); type();");
        const centre = JSON.parse(run("JSON.stringify(messageDraws())"));
        assert.equal(centre.map(d => d.text).join("").replace(/\s/g, ""),
            centredAnswer[0].slice(3).replace(/\s/g, ""), "the centred answer is drawn whole");
        const centreRight = Math.max(...centre.map(d => d.x + d.ink));
        check(centreRight <= 792, "the centred answer ends inside the frame: " + centreRight);
        check(Math.min(...centre.map(d => d.x)) >= 0, "the centred answer starts inside the frame");
        check(centre.every(d => d.size >= 8), "centred text at or above the floor");
    } finally {
        fs.rmSync(root, { recursive: true, force: true });
    }
}
// A custom list window (SceneCustomMenu draws its rows with drawTextEx and
// no width) and a message both draw a line coloured inside. Its live row is
// keyed by the plain text the screen monitor saw, and swaps the whole line.
// A log line built from a template swaps through a numeric row, with a
// number the row was not made from.
for (const mz of [false, true]) {
    const table = JSON.stringify({
        version: 1,
        exact: [["宝箱を開けた。", "Opened the chest."],
            ["ハロルドは剣を手に入れた！", "Harold got a sword!"]],
        patterns: [],
        numeric: [[["スライムに", 0, "のダメージ！"], ["The slime took ", 0, " damage!"]]],
    });
    const run = runtime(mz, { backstop: table }, messageEngine + String.raw`
        function Window_CustomMenuDataList() { Window_Base.call(this, 400, 200); }
        Window_CustomMenuDataList.prototype = Object.create(Window_Base.prototype);
        Window_CustomMenuDataList.prototype.constructor = Window_CustomMenuDataList;
        function Window_USKLOG() { Window_Base.call(this, 400, 200); }
        Window_USKLOG.prototype = Object.create(Window_Base.prototype);
        Window_USKLOG.prototype.constructor = Window_USKLOG;
        function shownText() { return drawn.map(function(d) { return d.text; }).join(""); }`);
    run('drawn.length = 0; controls.length = 0; new Window_CustomMenuDataList().drawTextEx("\\\\I[5]\\\\C[2]宝箱\\\\C[0]を開けた。", 0, 0)');
    assert.equal(run("shownText()"), "Opened the chest.", "the list row is swapped whole");
    assert.equal(run("JSON.stringify(controls.map(function(c) { return c[0]; }))"), "[5]",
        "the icon at the start of the row stays");
    run('drawn.length = 0; new Window_USKLOG().drawTextEx("\\\\C[2]スライム\\\\C[0]に37のダメージ！", 0, 0)');
    assert.equal(run("shownText()"), "The slime took 37 damage!", "a log line swaps through its numeric row");
    run('drawn.length = 0; $gameMessage._texts = ["\\\\C[2]ハロルド\\\\C[0]は剣を手に入れた！"]; win.startMessage(); type();');
    assert.equal(run("page()"), "Harold got a sword!", "a coloured message line is swapped whole");
}
// The coloured name inside a line has a row of its own as well. The whole
// line's answer still wins: swapping only the name would leave the rest of
// the line in the source language. A line with no whole answer still swaps
// its pieces.
for (const mz of [false, true]) {
    const table = JSON.stringify({
        version: 1,
        exact: [["ハロルド", "Harold"], ["スライム", "Slime"],
            ["ハロルドは剣を手に入れた！", "Harold got a sword!"]],
        patterns: [],
        numeric: [[["スライムに", 0, "のダメージ！"], ["The slime took ", 0, " damage!"]]],
    });
    const run = runtime(mz, { backstop: table }, messageEngine + String.raw`
        function Window_PartyLog() { Window_Base.call(this, 400, 200); }
        Window_PartyLog.prototype = Object.create(Window_Base.prototype);
        Window_PartyLog.prototype.constructor = Window_PartyLog;
        function shownText() { return drawn.map(function(d) { return d.text; }).join(""); }`);
    run('drawn.length = 0; new Window_PartyLog().drawTextEx("\\\\C[2]スライム\\\\C[0]に12のダメージ！", 0, 0)');
    assert.equal(run("shownText()"), "The slime took 12 damage!", "the whole log line wins over its name");
    run('drawn.length = 0; $gameMessage._texts = ["\\\\C[2]ハロルド\\\\C[0]は剣を手に入れた！"]; win.startMessage(); type();');
    assert.equal(run("page()"), "Harold got a sword!", "the whole message line wins over its name");
    run('drawn.length = 0; new Window_PartyLog().drawTextEx("\\\\C[2]ハロルド\\\\C[0]が来た。", 0, 0)');
    assert.equal(run("shownText()"), "Haroldが来た。", "with no whole answer the name alone is swapped");
}
// Draw-time translation: the load-time plugin in draw_time mode swaps a
// short source block for its long English answer as the message window reads
// it, before layout, so text fit wraps and pages the English. The game's own
// message text and data stay original.
for (const mz of [false, true]) {
    globalThis.__rpgmrtLoadTimeTest = true;
    const LT = require(join(__dirname, "../assets/RPGMrtLoadTime.js"));
    const loadTime = readFileSync(join(__dirname, "../assets/RPGMrtLoadTime.js"), "utf8");
    const answer = "Look for the key to the old door. It is hidden somewhere in the house at the far " +
        "end of the village road, under the stairs.";
    const list = [{ code: 101, indent: 0, parameters: ["", 0, 0, 2] },
        { code: 401, indent: 0, parameters: ["扉の鍵を探して。"] }, { code: 0, indent: 0, parameters: [] }];
    const map = { events: [null, { pages: [{ list }] }] };
    const translation = { v: 1, labels: {}, files: { "data/Map001.json": [
        { op: "splice", at: "/events/1/pages/0/list", index: 1, remove: 1, was: LT.wasHash(list),
          insert: [{ code: 401, indent: 0, parameters: [answer] }] }] } };
    const run = runtime(mz, {}, messageEngine + String.raw`
        function Game_Interpreter() {}
        Game_Interpreter.prototype.command101 = function() {
            $gameMessage._texts = [];
            for (var i = this._index + 1; this._list[i] && this._list[i].code === 401; i++) {
                $gameMessage.add(this._list[i].parameters[0]);
            }
            return true;
        };
        var __rpgmrtLoadTimeTest = true;
        var mapText = ${JSON.stringify(JSON.stringify(map))};
        var $dataMap = JSON.parse(mapText);`);
    run(loadTime);
    run(`var queued = [];
        RPGMrtLoadTime.installEarly(window, ${JSON.stringify(translation)},
            [[0x3041, 0x3096], [0x30a1, 0x30fa], [0x4e00, 0x9fff]], function() {}, {
                drawTime: true, schedule: function(fn) { queued.push(fn); },
                read: function(key) { return key === "data/Map001.json" ? mapText : null; }
            }).late();
        while (queued.length) queued.shift()();
        var interpreter = new Game_Interpreter();
        interpreter._list = $dataMap.events[1].pages[0].list;
        interpreter._index = 0;
        interpreter.command101();`);
    run("drawn.length = 0; pages.length = 0; win.pause = false; win._waitCount = 0; win.startMessage(); type();");
    const first = run("page()");
    assert.ok(run("win.pause"), "the first page waits for the player");
    assert.ok(first.length > 0 && first.length < answer.replace(/ /g, "").length,
        "the long answer does not fit one page: " + first);
    assert.ok(/^Look for the key/.test(first), "the first page is English: " + first);
    const shown = [first];
    for (let i = 0; i < 6 && run("win._textState !== null"); i++) {
        run("win.pause = false; win._waitCount = 0; type();");
        shown.push(run("page()"));
    }
    assert.ok(shown.length > 1, "the answer is paged");
    const glyphs = (text) => text.replace(/\s+/g, "");
    assert.equal(glyphs(shown.join("")), glyphs(answer), "every page together is the whole answer");
    check(run('drawn.every(function(d) { return d.window !== "message" || d.size >= 8; })'),
        "no message glyph is drawn below the 8 px floor");
    check(run('drawn.some(function(d) { return d.window === "message" && d.y > 0; })'),
        "the answer wraps onto further lines");
    assert.equal(run("$gameMessage.allText()"), "扉の鍵を探して。", "the game's own read stays original");
    assert.equal(run("mapText === JSON.stringify($dataMap)"), true, "the map data stays original");
}
console.log("TextFit fits live answers inside the visible window for MV and MZ.");
console.log("TextFit live redraw fixtures passed for MV and MZ.");
}

// Live table polling: picks up a new answer within 600 ms and does no file
// read when nothing changed.
{
    const os = require("os");
    const root = fs.mkdtempSync(join(os.tmpdir(), "rpgt-live-poll-"));
    fs.mkdirSync(join(root, "www"));
    fs.writeFileSync(join(root, ".rpgmrt-source"), '{"original":"/tmp/original"}\n');
    const table = join(root, "rpgmrt-live.jsonl");
    fs.writeFileSync(table, "");
    let stats = 0;
    let opens = 0;
    let reads = 0;
    let timerId = null;
    const run = runtime(true, {}, "", {
        Buffer,
        process: { cwd: () => join(root, "www"), versions: {} },
        require(name) {
            if (name !== "fs") return require(name);
            return {
                ...fs,
                lstatSync(file) {
                    if (file === table) stats++;
                    return fs.lstatSync(file);
                },
                openSync(file, flags) {
                    if (file === table) opens++;
                    return fs.openSync(file, flags);
                },
                readSync(fd, buffer, start, count, offset) {
                    reads++;
                    return fs.readSync(fd, buffer, start, count, offset);
                },
            };
        },
        setInterval(callback, milliseconds) {
            assert.equal(milliseconds, 500, "live table must poll every 500 ms");
            timerId = setInterval(callback, milliseconds);
            return timerId;
        },
        clearInterval(id) { clearInterval(id); },
    });
    // Initial poll saw an empty file: stat only, no open/read.
    assert.ok(stats >= 1);
    assert.equal(opens, 0, "unchanged empty file must not be opened");
    assert.equal(reads, 0, "unchanged empty file must not be read");

    const started = Date.now();
    fs.appendFileSync(table, JSON.stringify({ v: 1, exact: ["Quick answer", "Réponse rapide"] }) + "\n");
    (async () => {
        try {
            let pickedUpAt = null;
            while (Date.now() - started < 2000) {
                run("drawn.length = 0; new Window_Base().drawText('Quick answer', 0, 0, 440)");
                if (run("drawn[0].text") === "Réponse rapide") {
                    pickedUpAt = Date.now() - started;
                    break;
                }
                await new Promise(resolve => setTimeout(resolve, 25));
            }
            assert.ok(pickedUpAt !== null && pickedUpAt <= 600,
                "new live answer must be picked up within 600 ms, took " + pickedUpAt + " ms");
            const opensAfter = opens;
            const readsAfter = reads;
            const statsBeforeQuiet = stats;
            // Wait through at least one unchanged poll cycle: stat runs, no open/read.
            await new Promise(resolve => setTimeout(resolve, 650));
            assert.ok(stats > statsBeforeQuiet, "unchanged poll must still stat");
            assert.equal(opens, opensAfter, "unchanged poll must not open the file");
            assert.equal(reads, readsAfter, "unchanged poll must not read the file");
        } finally {
            if (timerId !== null) clearInterval(timerId);
            fs.rmSync(root, { recursive: true, force: true });
        }
    })().catch(err => {
        console.error(err);
        process.exit(1);
    });
}
