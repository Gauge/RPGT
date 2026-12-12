// Load-time translation plugin: operations, MV and MZ load hooks, the
// XMLHttpRequest and fetch fallbacks, plugin parameters and plugin text
// files, and labels swapped at draw time.
"use strict";
const assert = require("node:assert/strict");
const fs = require("node:fs");
const os = require("node:os");
const path = require("node:path");
const vm = require("node:vm");

globalThis.__rpgmrtLoadTimeTest = true;
const LT = require(path.join(__dirname, "..", "assets", "RPGMrtLoadTime.js"));

// ---- The hash matches the Rust reference values (loadtime.rs tests) ----
assert.equal(LT.wasHash("Hello"), "06414eeb824b58c7");
assert.equal(LT.wasHash({ parameters: ["é"], code: 401 }), "d429404ee4eec7c2");
assert.equal(LT.wasHash({ b: 1, a: [true, null, "x\"y"] }), LT.wasHash({ a: [true, null, "x\"y"], b: 1.0 }));

// ---- Operations: set, splice with a changed 401 count, mismatch ----
const line = (text) => ({ code: 401, indent: 0, parameters: [text] });
const mapOriginal = () => ({
    displayName: "Village",
    note: "memo",
    events: [null, { pages: [{ list: [
        { code: 101, indent: 0, parameters: ["", 0, 0, 2] }, line("one"), line("two"),
        { code: 102, indent: 0, parameters: [["yes", "no"], 1, 0, 2, 0] },
        { code: 0, indent: 0, parameters: [] }] }] }],
});
const mapOps = [
    { op: "set", at: "/note", was: LT.wasHash("memo"), to: "MEMO" },
    { op: "splice", at: "/events/1/pages/0/list", index: 1, remove: 2,
      was: LT.wasHash(mapOriginal().events[1].pages[0].list), insert: [line("ONE"), line("TWO"), line("THREE")] },
];
{
    const map = mapOriginal();
    const result = LT.applyOps(map, mapOps);
    assert.deepEqual(result, { applied: 2, skipped: 0 });
    assert.deepEqual(map.events[1].pages[0].list.map((c) => c.parameters[0]),
        ["", "ONE", "TWO", "THREE", ["yes", "no"], undefined]);
    assert.equal(map.note, "MEMO");
    // The operation's own value is never shared with the game's object.
    map.events[1].pages[0].list[1].parameters[0] = "changed by the game";
    assert.equal(mapOps[1].insert[0].parameters[0], "ONE");
}
{
    const updated = mapOriginal();
    updated.events[1].pages[0].list[2].parameters[0] = "two, revised";
    updated.note = "memo, revised";
    const skipped = [];
    const result = LT.applyOps(updated, mapOps, (op) => skipped.push(op.at));
    assert.deepEqual(result, { applied: 0, skipped: 2 });
    assert.deepEqual(skipped, ["/note", "/events/1/pages/0/list"]);
    assert.equal(updated.events[1].pages[0].list[1].parameters[0], "one");
}

// ---- A minimal engine ----
function makeEngine(files, kind) {
    const g = {};
    class XMLHttpRequest {
        open(method, url) { this._url = String(url); this.readyState = 1; this._json = null; }
        overrideMimeType() {}
        send() {
            this.readyState = 4;
            const file = this._url.split("?")[0];
            this.status = files[file] === undefined ? 404 : 200;
            this._text = files[file];
            if (this.responseType === "json") {
                try { this._json = JSON.parse(this._text); } catch (_) { /* Invalid JSON returns null. */ }
            }
            if (this.onload) { this.onload(); }
        }
    }
    Object.defineProperty(XMLHttpRequest.prototype, "responseText", {
        configurable: true, get() {
            if (this.responseType && this.responseType !== "text") throw new Error("InvalidStateError");
            return this._text;
        },
    });
    Object.defineProperty(XMLHttpRequest.prototype, "response", {
        configurable: true, get() { return this.responseType === "json" ? this._json : this._text; },
    });
    g.XMLHttpRequest = XMLHttpRequest;
    const loaded = [];
    g.DataManager = kind === "MV" ? {
        loadDataFile(name, src) {
            const xhr = new g.XMLHttpRequest();
            xhr.open("GET", "data/" + src);
            xhr.overrideMimeType("application/json");
            xhr.onload = function () {
                if (xhr.status < 400) {
                    g[name] = JSON.parse(xhr.responseText);
                    g.DataManager.onLoad(g[name]);
                }
            };
            g[name] = null;
            xhr.send();
        },
        onLoad(object) { loaded.push(JSON.stringify(object)); },
    } : {
        loadDataFile(name, src) {
            const xhr = new g.XMLHttpRequest();
            const url = "data/" + src;
            g[name] = null;
            xhr.open("GET", url);
            xhr.overrideMimeType("application/json");
            xhr.onload = () => this.onXhrLoad(xhr, name, src, url);
            xhr.send();
        },
        onXhrLoad(xhr, name, src, url) {
            if (xhr.status < 400) {
                g[name] = JSON.parse(xhr.responseText);
                this.onLoad(g[name]);
            }
        },
        onLoad(object) { loaded.push(JSON.stringify(object)); },
    };
    g.Response = class Response {
        constructor(body, init) { this._body = body; this.status = init ? init.status : 200; this.ok = this.status < 400; }
        clone() { return new g.Response(this._body, { status: this.status }); }
        text() { return Promise.resolve(this._body); }
        json() { return Promise.resolve(JSON.parse(this._body)); }
    };
    g.fetch = (url) => Promise.resolve(new g.Response(files[url], { status: 200 }));
    return { g, loaded };
}

const items = [null, { id: 1, name: "ポーション", description: "体力を回復する" },
    { id: 2, name: "ハイポーション", description: "体力を大きく回復する" }];
const translation = {
    v: 1,
    files: {
        "data/Items.json": [
            { op: "set", at: "/1/description", was: LT.wasHash("体力を回復する"), to: "Restores health." },
            { op: "set", at: "/2/description", was: LT.wasHash("別の説明"), to: "Stale." },
        ],
        "data/Map001.json": mapOps,
    },
    labels: {
        "ポーション": { to: "Potion", where: ["Items.json:/1/name"] },
        "ハイポーション": { to: "Hi-Potion", where: ["Items.json:/2/name"] },
        "ハロルド": { to: "Harold", where: ["Actors.json:/1/name"] },
        "Lv": { to: "Level", where: ["System.json:/terms/basic/1"] },
    },
};
const sourceRanges = [[0x3041, 0x3096], [0x30a1, 0x30fa], [0x4e00, 0x9fff]];
const dataFiles = {
    "data/Items.json": JSON.stringify(items),
    "data/Map001.json": JSON.stringify(mapOriginal()),
};

for (const kind of ["MV", "MZ"]) {
    const { g, loaded } = makeEngine(dataFiles, kind);
    const log = [];
    LT.install(g, translation, sourceRanges, (row) => log.push(row));
    g.DataManager.loadDataFile("$dataItems", "Items.json");
    g.DataManager.loadDataFile("$dataMap", "Map001.json");
    // Applied before the engine's onLoad saw the object.
    const seenItems = JSON.parse(loaded[0]);
    assert.equal(seenItems[1].description, "Restores health.", kind);
    assert.equal(seenItems[2].description, "体力を大きく回復する", kind);
    // Labels stay original in memory.
    assert.equal(g.$dataItems[1].name, "ポーション", kind);
    assert.equal(g.$dataMap.events[1].pages[0].list.length, 6, kind);
    assert.deepEqual(log.filter((row) => row.kind === "mismatch"),
        [{ kind: "mismatch", file: "data/Items.json", at: "/2/description", op: "set", why: "hash" }], kind);
    const timing = log.filter((row) => row.kind === "timing").map((row) => [row.file, row.applied, row.skipped]);
    assert.deepEqual(timing, [["data/Items.json", 1, 1], ["data/Map001.json", 2, 0]], kind);
    // Unknown files load untouched.
    g.DataManager.loadDataFile("$dataSkills", "Skills.json");
}

// ---- Other loaders: XMLHttpRequest outside DataManager, and fetch ----
{
    const { g } = makeEngine(dataFiles, "MZ");
    LT.install(g, translation, sourceRanges, () => {});
    const xhr = new g.XMLHttpRequest();
    xhr.open("GET", "data/Items.json");
    xhr.send();
    assert.equal(JSON.parse(xhr.responseText)[1].description, "Restores health.");
    assert.equal(JSON.parse(xhr.response)[1].description, "Restores health.");
    dataFiles["data/Untranslated.json"] = '{"description":"Original description"}';
    xhr.open("GET", "data/Untranslated.json");
    xhr.send();
    assert.deepEqual(JSON.parse(xhr.responseText), { description: "Original description" });
    assert.equal(xhr.response, xhr.responseText);
    delete dataFiles["data/Untranslated.json"];
    const custom = new g.XMLHttpRequest();
    const ownText = { configurable: true, enumerable: true, get: () => "custom text" };
    const ownResponse = { configurable: true, writable: true, value: "custom response" };
    Object.defineProperties(custom, { responseText: ownText, response: ownResponse });
    const url = new URL("https://fixture.invalid/data/Items.json");
    dataFiles[String(url)] = dataFiles["data/Items.json"];
    custom.open("GET", url);
    custom.send();
    assert.equal(JSON.parse(custom.responseText)[1].description, "Restores health.");
    assert.equal(JSON.parse(custom.response)[1].description, "Restores health.");
    custom.open("GET", "data/Untranslated.json");
    assert.equal(custom.responseText, "custom text");
    assert.equal(custom.response, "custom response");
    assert.equal(Object.getOwnPropertyDescriptor(custom, "responseText").get, ownText.get);
    assert.equal(Object.getOwnPropertyDescriptor(custom, "responseText").enumerable, true);
    assert.equal(Object.getOwnPropertyDescriptor(custom, "response").writable, true);
    delete dataFiles[String(url)];
    const plain = new g.XMLHttpRequest();
    plain.open("GET", "data/Map001.json?x=1");
    plain.send();
    assert.equal(JSON.parse(plain.responseText).events[1].pages[0].list[1].parameters[0], "ONE");
    const json = new g.XMLHttpRequest();
    json.open("GET", "data/Items.json");
    json.responseType = "json";
    assert.equal(json.response, null);
    json.send();
    assert.equal(json.response[1].description, "Restores health.");
    assert.equal(json.response, json.response, "the same parsed response object is retained");
    assert.throws(() => json.responseText, /InvalidStateError/);
    g.fetch("data/Items.json").then((response) => response.json()).then((data) => {
        assert.equal(data[1].description, "Restores health.");
        console.log("fetch hook ok");
    }).catch((error) => { console.error(error); process.exitCode = 1; });
}
assert.equal(LT.dataKey("www/data/Map012.json"), "data/Map012.json");
assert.equal(LT.dataKey("img/data/x.png"), null);

// ---- Labels at draw time ----
{
    const labels = {};
    Object.keys(translation.labels).forEach((key) => { labels[key] = translation.labels[key].to; });
    const swap = LT.makeSwapper(labels, sourceRanges);
    // A whole label, a label inside a translated template, longest first.
    assert.equal(swap("ハイポーション"), "Hi-Potion");
    assert.equal(swap("Obtained ハイポーション!"), "Obtained Hi-Potion!");
    assert.equal(swap("ポーション x3, ハイポーション x1"), "Potion x3, Hi-Potion x1");
    // Inside an untranslated sentence the label is not a whole span: a miss.
    assert.equal(swap("ポーションを手に入れた"), "ポーションを手に入れた");
    // Adjacent labels are two spans.
    assert.equal(swap("ハロルドポーション"), "HaroldPotion");
    // A label without source-script letters needs word boundaries.
    assert.equal(swap("Lv 5"), "Level 5");
    assert.equal(swap("Lvl"), "Lvl");
    // Escape codes around a label are kept.
    assert.equal(swap("\x1bC[2]ハロルド\x1bC[0] joined!"), "\x1bC[2]Harold\x1bC[0] joined!");
    // Without distinct scripts every label needs word boundaries.
    const shared = LT.makeSwapper({ Herb: "Kraut" }, []);
    assert.equal(shared("Got Herb."), "Got Kraut.");
    assert.equal(shared("Herbal tea"), "Herbal tea");
}
{
    // \N[1] and "%1" templates through Window_Base.convertEscapeCharacters.
    const { g } = makeEngine({}, "MZ");
    const actors = { 1: "ハロルド" };
    class Window_Base {
        convertEscapeCharacters(text) {
            return text.replace(/\\N\[(\d+)\]/g, (_, id) => actors[id]);
        }
        drawText(text) { this.drawn = text; }
        drawTextEx(text) { this.shown = this.convertEscapeCharacters(text); return this.shown; }
    }
    class Window_Message extends Window_Base {
        convertEscapeCharacters(text) { return "\x1b{" + text.replace(/\\G/g, "Gold"); }
        startMessage(text) { return this.convertEscapeCharacters(text); }
    }
    class Window_Plain extends Window_Base {}
    g.Window_Base = Window_Base;
    g.Window_Message = Window_Message;
    g.Window_Plain = Window_Plain;
    const drawn = [];
    g.Bitmap = class Bitmap { drawText(text) { drawn.push(text); } };
    const labels = translation.labels;
    LT.install(g, { v: 1, files: {}, labels }, sourceRanges, () => {});
    const win = new Window_Plain();
    // Drawn: labels swapped in the converter's result.
    assert.equal(win.drawTextEx("\\N[1]: Let's go."), "Harold: Let's go.");
    const format = (template, value) => template.replace("%1", value);
    assert.equal(win.drawTextEx(format("%1 was obtained!", "ポーション")), "Potion was obtained!");
    assert.equal(win.drawTextEx("\\N[1]は走った"), "ハロルドは走った");
    assert.equal(new Window_Message().startMessage("ハロルド"), "\x1b{Harold");
    // Read by the game's own code: what the engine returns.
    assert.equal(win.convertEscapeCharacters("\\N[1]: Let's go."), "ハロルド: Let's go.");
    assert.equal(new Window_Message().convertEscapeCharacters("ハロルド"), "\x1b{ハロルド");
    win.drawText("ハイポーション");
    assert.equal(win.drawn, "Hi-Potion");
    new g.Bitmap().drawText("ポーション", 0, 0, 100, 36);
    assert.deepEqual(drawn, ["Potion"]);
}
// ---- Plugin parameters: rewritten in PluginManager's store ----
const helpJa = "メニューを開きます。";
const listJa = JSON.stringify([JSON.stringify({ Name: "装備", Help: "装備を変更します。", Symbol: "equip" })]);
const paramOps = [
    { op: "param", plugin: "Menu", at: "/Help", was: LT.wasHash(helpJa), to: "Opens the menu." },
    { op: "param", plugin: "Menu", at: "/List/0/Help", was: LT.wasHash("装備を変更します。"), to: "Change equipment." },
    // The game was updated: this original is gone.
    { op: "param", plugin: "Menu", at: "/Note", was: LT.wasHash("古い文です。"), to: "Stale." },
    { op: "param", plugin: "Absent", at: "/Text", was: LT.wasHash("x"), to: "y" },
];
function pluginList() {
    return [
        { name: "Menu", status: true, description: "", parameters: {
            Command: "アイテム", Help: helpJa, Symbol: "item", Image: "Title1", List: listJa, Note: "新しい文です。" } },
    ];
}
{
    const params = pluginList()[0].parameters;
    const skipped = [];
    const result = LT.applyParameters({ _parameters: { menu: params } }, paramOps, (op) => skipped.push(op.at));
    assert.deepEqual(result, { applied: 2, skipped: 2 });
    assert.deepEqual(skipped, ["/Note", "/Text"]);
    assert.equal(params.Help, "Opens the menu.");
    const list = JSON.parse(params.List).map((item) => JSON.parse(item));
    assert.deepEqual(list, [{ Name: "装備", Help: "Change equipment.", Symbol: "equip" }]);
    // Labels and refused values (symbols, file names) are not operations.
    assert.equal(params.Command, "アイテム");
    assert.equal(params.Symbol, "item");
    assert.equal(params.Image, "Title1");
    assert.equal(params.Note, "新しい文です。");
}

// ---- The real start-up, twice in the plugin list, in MV and MZ ----
function bootPlugins(kind, withEarly) {
    const dir = fs.mkdtempSync(path.join(os.tmpdir(), "rpgt-lt-boot-"));
    fs.writeFileSync(path.join(dir, ".rpgmrt-source"), "{}");
    const file = path.join(dir, "rpgmrt-translation.japanese-english.json");
    fs.writeFileSync(file, JSON.stringify({
        v: 1, files: { "js/plugins.js": paramOps },
        labels: { "アイテム": { to: "Items", where: ["js/plugins.js:Menu/Command"] } },
    }));
    const source = fs.readFileSync(path.join(__dirname, "..", "assets", "RPGMrtLoadTime.js"), "utf8");
    const own = { file, name: path.basename(file), ranges: "[[12353,12438],[12449,12538],[19968,40959]]" };
    const list = [{ name: "RPGMrtBootGuard", status: true, parameters: {} }];
    if (withEarly) { list.push({ name: "RPGMrtLoadTimeEarly", status: true, parameters: own }); }
    list.push(...pluginList(), { name: "TranslatorTextFit", status: true, parameters: {} },
        { name: "RPGMrtLoadTime", status: true, parameters: own });
    const seen = {};
    const context = {
        console, process: { cwd: () => dir }, setTimeout,
        // Its own copy of the fs module, so the hooks stay in this context.
        require: (name) => (name === "fs" ? { ...fs } : require(name)),
        document: { currentScript: null },
    };
    context.window = context;
    context.Window_Base = class Window_Base { drawText(text) { this.drawn = text; } };
    context.Bitmap = class Bitmap { drawText() {} };
    context.originalDraw = context.Window_Base.prototype.drawText;
    const scripts = {
        RPGMrtBootGuard: "",
        TranslatorTextFit: "",
        RPGMrtLoadTimeEarly: source,
        RPGMrtLoadTime: source,
        // A plugin reading its parameters when its script runs, as most do.
        Menu: "seen.help = PluginManager.parameters('Menu').Help; seen.command = PluginManager.parameters('Menu').Command; seen.hooked = Window_Base.prototype.drawText !== originalDraw;",
    };
    context.seen = seen;
    vm.createContext(context);
    // The engine's own PluginManager.setup: every enabled plugin's
    // parameters are stored before the first plugin script runs.
    vm.runInContext(kind === "MV" ? `
        var PluginManager = { _scripts: [], _parameters: {}, _queue: [] };
        PluginManager.setup = function (plugins) {
            plugins.forEach(function (plugin) {
                if (plugin.status && this._scripts.indexOf(plugin.name) < 0) {
                    this.setParameters(plugin.name, plugin.parameters);
                    this.loadScript(plugin.name + ".js");
                    this._scripts.push(plugin.name);
                }
            }, this);
        };
        PluginManager.parameters = function (name) { return this._parameters[name.toLowerCase()] || {}; };
        PluginManager.setParameters = function (name, parameters) { this._parameters[name.toLowerCase()] = parameters; };
        PluginManager.loadScript = function (name) { this._queue.push("js/plugins/" + name); };
    ` : `
        class PluginManager {
            static setup(plugins) {
                for (const plugin of plugins) {
                    const name = plugin.name;
                    if (plugin.status && !this._scripts.includes(name)) {
                        this.setParameters(name, plugin.parameters);
                        this.loadScript(name);
                        this._scripts.push(name);
                    }
                }
            }
            static parameters(name) { return this._parameters[name.toLowerCase()] || {}; }
            static setParameters(name, parameters) { this._parameters[name.toLowerCase()] = parameters; }
            static loadScript(filename) { this._queue.push("js/plugins/" + filename + ".js"); }
        }
        PluginManager._scripts = []; PluginManager._parameters = {}; PluginManager._queue = [];
        window.PluginManager = PluginManager;
    `, context);
    context.$plugins = list;
    vm.runInContext("PluginManager.setup($plugins)", context);
    const queue = vm.runInContext("PluginManager._queue", context);
    for (const url of queue) {
        const name = url.replace(/^js\/plugins\//, "").replace(/\.js$/, "");
        context.document.currentScript = { src: "file:///game/" + url };
        vm.runInContext(scripts[name], context, { filename: name + ".js" });
        context.document.currentScript = null;
    }
    const log = fs.readFileSync(path.join(dir, "rpgmrt-loadtime.jsonl"), "utf8").trim().split("\n").map(JSON.parse);
    const win = new context.Window_Base();
    win.drawText("アイテム");
    fs.rmSync(dir, { recursive: true, force: true });
    return { seen, log, drawn: win.drawn };
}
for (const kind of ["MV", "MZ"]) {
    const { seen, log, drawn } = bootPlugins(kind, true);
    // Translated before the plugin's own script read it.
    assert.equal(seen.help, "Opens the menu.", kind);
    // A label stays original in memory, and is drawn translated.
    assert.equal(seen.command, "アイテム", kind);
    assert.equal(drawn, "Items", kind);
    // The draw hooks come from the later entry, after the other plugins.
    assert.equal(seen.hooked, false, kind);
    assert.equal(log.filter((row) => row.kind === "loaded").length, 1, kind);
    assert.deepEqual(log.filter((row) => row.kind === "mismatch").map((row) => row.at),
        ["/Menu/Note", "/Absent/Text"], kind);
    // Without the early entry the later one still applies everything, after
    // the other plugins have read their parameters.
    const late = bootPlugins(kind, false);
    assert.equal(late.seen.help, helpJa, kind);
    assert.equal(late.drawn, "Items", kind);
}

// ---- Plugin text files: fs, XMLHttpRequest and fetch ----
const sjis = (bytes) => Uint8Array.from(bytes);
// "id,はい\r\nmsg,長い文\r\n" in UTF-8 with a byte-order mark.
const csvText = "\ufeffid,\"はい\"\r\nmsg,\"長い文です。\"\r\n";
const csvBytes = Buffer.from(csvText, "utf8");
const cellStart = csvText.indexOf("\"長い文です。\"") - 1;
const cellEnd = cellStart + "\"長い文です。\"".length;
const cellByteStart = Buffer.byteLength(csvText.slice(0, cellStart + 1), "utf8");
const cellByteEnd = cellByteStart + Buffer.byteLength("\"長い文です。\"", "utf8");
const textFiles = {
    "data/scene/lines.csv": [
        { op: "cell", row: 1, col: 1, start: cellStart, end: cellEnd, bstart: cellByteStart, bend: cellByteEnd,
          was: LT.wasHash("\"長い文です。\""), to: "\"A long sentence.\"" },
        // A cell that changed since the translation was made.
        { op: "cell", row: 0, col: 1, start: 3, end: 7, bstart: 6, bend: 14, was: LT.wasHash("\"いいえ\""), to: "\"No\"" },
    ],
    // Shift_JIS: "id,はい" with the replacement's own bytes.
    "data/sjis.csv": [
        { op: "cell", row: 0, col: 1, start: 3, end: 5, bstart: 3, bend: 7, was: LT.wasHash("はい"), to: "Yes",
          charset: "shift_jis", raw: "596573" },
    ],
    "data/Items.json": translation.files["data/Items.json"],
};
const sjisBytes = sjis([0x69, 0x64, 0x2c, 0x82, 0xcd, 0x82, 0xa2]);
const expectedCsv = "\ufeffid,\"はい\"\r\nmsg,\"A long sentence.\"\r\n";
{
    const disk = {
        "/game/www/data/scene/lines.csv": csvBytes,
        "/game/www/data/sjis.csv": Buffer.from(sjisBytes),
        "/game/www/data/Items.json": Buffer.from(JSON.stringify(items)),
        "/game/www/data/other.csv": Buffer.from("a,b"),
        "C:\\game\\www\\data\\scene\\lines.csv": csvBytes,
    };
    function rawRead(file, options) {
        const bytes = disk[file];
        if (!bytes) { throw new Error("ENOENT " + file); }
        const encoding = typeof options === "string" ? options : options && options.encoding;
        return encoding ? bytes.toString(encoding) : Buffer.from(bytes);
    }
    const fakeFs = {
        readFileSync: rawRead,
        readFile(file, options, done) {
            if (typeof options === "function") { done = options; options = undefined; }
            let data;
            try { data = rawRead(file, options); } catch (error) { setTimeout(() => done(error)); return; }
            setTimeout(() => done(null, data));
        },
    };
    fakeFs.promises = { readFile: (file, options) => Promise.resolve(rawRead(file, options)) };
    const g = {};
    const log = [];
    LT.install(g, { v: 1, files: textFiles, labels: {} }, sourceRanges, (row) => log.push(row), { fs: fakeFs });
    // Text reads keep the byte-order mark; byte reads get bytes back.
    assert.equal(fakeFs.readFileSync("/game/www/data/scene/lines.csv", "utf8"), expectedCsv);
    assert.equal(fakeFs.readFileSync("/game/www/data/scene/lines.csv", { encoding: "utf8" }), expectedCsv);
    const asBytes = fakeFs.readFileSync("C:\\game\\www\\data\\scene\\lines.csv");
    assert.ok(Buffer.isBuffer(asBytes));
    assert.equal(asBytes.toString("utf8"), expectedCsv);
    // Shift_JIS read as bytes and decoded by the plugin itself.
    const sjisRead = fakeFs.readFileSync("/game/www/data/sjis.csv");
    assert.equal(new TextDecoder("shift_jis").decode(sjisRead), "id,Yes");
    // A data file read through fs is the patched object.
    assert.equal(JSON.parse(fakeFs.readFileSync("/game/www/data/Items.json", "utf8"))[1].description, "Restores health.");
    // Files without operations are untouched.
    assert.equal(fakeFs.readFileSync("/game/www/data/other.csv", "utf8"), "a,b");
    assert.deepEqual(log.filter((row) => row.kind === "mismatch" && row.file === "data/scene/lines.csv")[0],
        { kind: "mismatch", file: "data/scene/lines.csv", at: "/0/1", op: "cell", why: "hash" });
    fakeFs.readFile("/game/www/data/scene/lines.csv", "utf8", (error, text) => {
        assert.equal(error, null);
        assert.equal(text, expectedCsv);
        console.log("fs.readFile hook ok");
    });
    fakeFs.promises.readFile("/game/www/data/scene/lines.csv").then((bytes) => {
        assert.equal(bytes.toString("utf8"), expectedCsv);
        console.log("fs.promises hook ok");
    }).catch((error) => { console.error(error); process.exitCode = 1; });
}
{
    // XMLHttpRequest decodes the text itself (the byte-order mark is gone)
    // or hands over the bytes.
    const decoded = csvText.slice(1);
    const { g } = makeEngine({ "data/scene/lines.csv": decoded }, "MZ");
    LT.install(g, { v: 1, files: textFiles, labels: {} }, sourceRanges, () => {});
    const xhr = new g.XMLHttpRequest();
    xhr.open("GET", "data/scene/lines.csv?ver=2");
    xhr.send();
    assert.equal(xhr.responseText, expectedCsv.slice(1));
    assert.equal(xhr.response, expectedCsv.slice(1));
    // A loader that asks for the bytes and decodes Shift_JIS itself.
    const b = {};
    b.XMLHttpRequest = class {
        open(method, url) { this._url = url; }
        send() { this.readyState = 4; this.status = 200; }
    };
    Object.defineProperty(b.XMLHttpRequest.prototype, "responseText", { configurable: true, get() { return ""; } });
    Object.defineProperty(b.XMLHttpRequest.prototype, "response", {
        configurable: true, get() { return new Uint8Array(sjisBytes).buffer; },
    });
    LT.install(b, { v: 1, files: textFiles, labels: {} }, sourceRanges, () => {});
    const binary = new b.XMLHttpRequest();
    binary.responseType = "arraybuffer";
    binary.open("GET", "data/sjis.csv");
    binary.send();
    assert.equal(new TextDecoder("shift_jis").decode(new Uint8Array(binary.response)), "id,Yes");
    g.fetch = (url) => Promise.resolve(new Response(url.indexOf("sjis") >= 0 ? sjisBytes : csvBytes, { status: 200 }));
    g.Response = Response;
    LT.install(g, { v: 1, files: textFiles, labels: {} }, sourceRanges, () => {});
    g.fetch("data/scene/lines.csv").then((response) => response.text()).then((text) => {
        assert.equal(text, expectedCsv.slice(1));
        return g.fetch("data/sjis.csv").then((response) => response.arrayBuffer());
    }).then((buffer) => {
        assert.equal(new TextDecoder("shift_jis").decode(new Uint8Array(buffer)), "id,Yes");
        console.log("fetch text-file hook ok");
    }).catch((error) => { console.error(error); process.exitCode = 1; });
}
{
    // A cell whose original changed is skipped, the rest still applied.
    const skipped = [];
    const result = LT.applyTextOps(csvText, textFiles["data/scene/lines.csv"], (op) => skipped.push(op.row));
    assert.deepEqual([result.applied, result.skipped, skipped], [1, 1, [0]]);
    const bytes = LT.applyByteOps(new Uint8Array(csvBytes), textFiles["data/scene/lines.csv"], () => {});
    assert.equal(Buffer.from(bytes.bytes).toString("utf8"), expectedCsv);
}

// ---- Labels in PIXI.Text and on a bare canvas ----
{
    const g = {};
    const painted = [];
    class CanvasRenderingContext2D {
        fillText(text) { painted.push(["fill", text]); }
        strokeText(text) { painted.push(["stroke", text]); }
    }
    g.CanvasRenderingContext2D = CanvasRenderingContext2D;
    const context = new CanvasRenderingContext2D();
    class Text {
        constructor(text) { this._text = ""; this.text = text; }
        get text() { return this._text; }
        set text(value) { if (this._text !== value) { this._text = value; this.dirty = true; } }
        updateText() { context.strokeText(this._text); context.fillText(this._text); this.rendered = this._text; this.dirty = false; }
    }
    g.PIXI = { Text };
    g.Bitmap = class Bitmap { drawText(text) { context.fillText(text); } };
    LT.install(g, { v: 1, files: {}, labels: translation.labels }, sourceRanges, () => {});
    const label = new g.PIXI.Text("ハイポーション");
    label.updateText();
    assert.equal(label.rendered, "Hi-Potion");
    assert.equal(label.text, "ハイポーション");
    assert.deepEqual(painted.splice(0), [["stroke", "Hi-Potion"], ["fill", "Hi-Potion"]]);
    // A bare canvas swaps only exact labels.
    context.fillText("ポーション", 0, 0);
    context.strokeText("ポーション", 0, 0);
    context.fillText("ポーション x3", 0, 0);
    assert.deepEqual(painted.splice(0), [["fill", "Potion"], ["stroke", "Potion"], ["fill", "ポーション x3"]]);
    // Text the Bitmap hook already swapped is not looked up again.
    new g.Bitmap().drawText("ポーション");
    assert.deepEqual(painted.splice(0), [["fill", "Potion"]]);
}

// ---- rpgmrt-loadtime.jsonl 1 MiB size cap ----
{
    const dir = fs.mkdtempSync(path.join(os.tmpdir(), "rpgmrt-loadtime-cap-"));
    try {
        const log = LT.makeLog(fs, dir);
        const pad = "x".repeat(4000);
        for (let i = 0; i < 400; i++) {
            log({ kind: "live", ops: i, labels: 0, skipped: 0, note: pad });
        }
        const file = path.join(dir, "rpgmrt-loadtime.jsonl");
        const size = fs.statSync(file).size;
        assert.ok(size > 0 && size <= 1024 * 1024, `expected 0 < size <= 1 MiB, got ${size}`);
        const lines = fs.readFileSync(file, "utf8").trim().split("\n");
        assert.ok(lines.length < 400, "rows past 1 MiB must be dropped");
        assert.equal(JSON.parse(lines[0]).ops, 0);
    } finally {
        fs.rmSync(dir, { recursive: true, force: true });
    }
}
console.log("load-time runtime fixtures passed");
