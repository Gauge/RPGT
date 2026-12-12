// Load-time translation, live answers: a newer translation file is applied
// to the data objects the game already holds (a set, a splice that replaces
// the list instead of changing it under a running event, an operation that
// supersedes another), labels swap with the new answers, drawn rows go to
// text fit and the windows are redrawn. A map loaded after the answer gets
// it at load. The watcher reads a rewritten file once.
"use strict";
const assert = require("node:assert/strict");
const fs = require("node:fs");
const os = require("node:os");
const path = require("node:path");
require("./loadtime_hook_safety");

globalThis.__rpgmrtLoadTimeTest = true;
const LT = require(path.join(__dirname, "..", "assets", "RPGMrtLoadTime.js"));

const line = (text) => ({ code: 401, indent: 0, parameters: [text] });
const map = (first, second) => ({
    displayName: "",
    events: [null, { pages: [{ list: [
        { code: 101, indent: 0, parameters: ["", 0, 0, 2] }, line(first),
        { code: 101, indent: 0, parameters: ["", 0, 0, 2] }, line(second),
        { code: 0, indent: 0, parameters: [] }] }] }],
});
const items = [null,
    { id: 1, name: "ポーション", description: "体力を回復する" },
    { id: 2, name: "エーテル", description: "魔力を回復する" }];
const listOf = (m) => m.events[1].pages[0].list;

function makeEngine(files, kind) {
    const g = {};
    g.DataManager = {
        loadDataFile(name, src) {
            g[name] = null;
            const object = JSON.parse(files["data/" + src]);
            if (kind === "MZ") {
                this.onXhrLoad({ status: 200, responseText: files["data/" + src] }, name, src);
            } else {
                g[name] = object;
                this.onLoad(object);
            }
        },
        onXhrLoad(xhr, name) {
            g[name] = JSON.parse(xhr.responseText);
            this.onLoad(g[name]);
        },
        onLoad() {},
    };
    const calls = [];
    g.__rpgmrtLiveRows = {
        apply(rows) { calls.push(["apply", rows]); },
        redraw(force) { calls.push(["redraw", force]); },
    };
    return { g, calls };
}

const sourceRanges = [[0x3041, 0x3096], [0x30a1, 0x30fa], [0x4e00, 0x9fff]];
const original = map("ようこそ。", "扉は北。");
const files = {
    "data/Items.json": JSON.stringify(items),
    "data/Map001.json": JSON.stringify(original),
    "data/Map002.json": JSON.stringify(map("井戸だ。", "冷たい。")),
};
const firstSplice = {
    op: "splice", at: "/events/1/pages/0/list", index: 1, remove: 1,
    was: LT.wasHash(listOf(original)), insert: [line("Welcome"), line("to the village.")],
};
const translation = {
    v: 1,
    files: {
        "data/Items.json": [
            { op: "set", at: "/1/description", was: LT.wasHash("体力を回復する"), to: "Restores HP" },
        ],
        "data/Map001.json": [firstSplice],
    },
    labels: { "ポーション": { to: "Potion", where: ["Items.json:/1/name"] } },
    drawn: [],
    seen: [],
};

// The next version: Translate answered more while the game ran.
const secondSplice = {
    op: "splice", at: "/events/1/pages/0/list", index: 1, remove: 3,
    was: LT.wasHash(listOf(original)),
    insert: [line("Welcome"), line("to the village."), { code: 101, indent: 0, parameters: ["", 0, 0, 2] },
        line("The door is north.")],
};
const next = JSON.parse(JSON.stringify(translation));
next.live = {
    files: {
        "data/Items.json": [
            { op: "set", at: "/1/description", was: LT.wasHash("体力を回復する"), to: "Restores health." },
            { op: "set", at: "/2/description", was: LT.wasHash("魔力を回復する"), to: "Restores mana." },
        ],
        "data/Map001.json": [secondSplice],
        "data/Map002.json": [
            { op: "set", at: "/events/1/pages/0/list/1/parameters/0", was: LT.wasHash("井戸だ。"), to: "A well." },
        ],
    },
    labels: { "エーテル": { to: "Ether", where: ["Items.json:/2/name"] } },
    drawn: [{ v: 1, exact: ["扉は北。", "The door is north."] }],
};

const empty = { v: 1, files: {}, labels: {} };
const set = (at, original, to = "Answer") => ({ op: "set", at, was: LT.wasHash(original), to });
const live = (files, drawn = []) => ({ ...empty, live: { files, drawn } });

// A getter-only field installed by a plugin after the engine parses the data.
// The same answer still applies at the next start, before onLoad defines it.
for (const kind of ["MV", "MZ"]) {
    const file = "data/Skills.json", other = "data/Items.json";
    const gameFiles = {
        [file]: JSON.stringify([null, { message1: "合図が響く。", message2: "光が差す。" }]),
        [other]: JSON.stringify({ text: "旗が揺れる。" }),
    };
    const answer = live({
        [file]: [set("/1/message1", "合図が響く。", "A signal sounds."), set("/1/message2", "光が差す。")],
        [other]: [set("/text", "旗が揺れる。")],
    });
    function setup(snapshot, log) {
        const { g } = makeEngine(gameFiles, kind);
        let calls = 0;
        const saved = new WeakMap();
        const getter = function () { calls++; return saved.get(this); };
        g.DataManager.onLoad = function (object) {
            if (object !== g.$dataSkills) return;
            saved.set(object[1], object[1].message1);
            Object.defineProperty(object[1], "message1", { configurable: true, get: getter });
        };
        const installed = LT.install(g, snapshot, [], (row) => log.push(row));
        g.DataManager.loadDataFile("$dataSkills", "Skills.json");
        g.DataManager.loadDataFile("$dataItems", "Items.json");
        return { g, installed, calls: () => calls, getter };
    }
    const log = [];
    const { g, installed, calls, getter } = setup(empty, log);
    assert.deepEqual(installed.update(answer), { ops: 2, labels: 0, skipped: 1 }, kind);
    assert.equal(calls(), 0, kind);
    assert.equal(Object.getOwnPropertyDescriptor(g.$dataSkills[1], "message1").get, getter, kind);
    assert.equal(g.$dataSkills[1].message1, "合図が響く。", kind);
    assert.equal(g.$dataSkills[1].message2, "Answer", kind);
    assert.equal(g.$dataItems.text, "Answer", kind);
    assert.deepEqual(log.filter((row) => row.kind === "mismatch"), [
        { kind: "mismatch", file, at: "/1/message1", op: "set", why: "accessor", live: true },
    ], kind);
    assert.equal(setup(answer, []).g.$dataSkills[1].message1, "A signal sounds.", kind);
}

// Each skip has its own check so a broad catch cannot hide a getter call,
// failed revert or partial write to a running event's array.
{
    const file = "data/Skills.json";
    const { g } = makeEngine({ [file]: JSON.stringify({
        boom: { text: "source" }, counted: "source", setter: "source",
        frozen: { text: "source" }, locked: "source", list: ["source"],
        nested: [{ text: "source" }], good: "source", undo: "source", undoList: ["source"],
    }) }, "MZ");
    const log = [];
    const splice = (at) => ({ op: "splice", at, index: 0, remove: 1,
        was: LT.wasHash(["source"]), insert: ["first", "second"] });
    const installed = LT.install(g, live({ [file]: [set("/undo", "source"), splice("/undoList")] }),
        [], (row) => log.push(row));
    g.DataManager.loadDataFile("$dataSkills", "Skills.json");
    const root = g.$dataSkills;
    let throwing = 0, reads = 0, writes = 0, attempts = 0;
    const counted = () => { reads++; return "source"; };
    Object.defineProperties(root, {
        boom: { get() { throwing++; throw new Error("private fixture"); } },
        counted: { get: counted },
        setter: { get: counted, set() { writes++; } },
        locked: { writable: false },
        undo: { get: counted, set() { writes++; } },
    });
    Object.freeze(root.frozen);
    Object.freeze(root.list);
    Object.freeze(root.undoList);
    Object.defineProperty(root.nested[0], "text", { get: counted });
    root.trapped = new Proxy({ text: "source" }, {
        getOwnPropertyDescriptor() { attempts++; throw new Error("private fixture"); },
    });
    const answer = live({ [file]: [
        set("/boom/text", "source"), set("/counted", "source"), set("/setter", "source"),
        set("/frozen/text", "source"), set("/locked", "source"), splice("/list"),
        { ...splice("/nested"), was: LT.wasHash([{ text: "source" }]) },
        set("/trapped/text", "source"), set("/good", "source"),
    ] });
    assert.deepEqual(installed.update(answer), { ops: 1, labels: 0, skipped: 10 });
    assert.equal(root.good, "Answer");
    assert.deepEqual(root.list, ["source"]);
    assert.deepEqual(root.undoList, ["first", "second"]);
    for (let i = 0; i < 1000; i++) {
        assert.deepEqual(installed.update(answer), { ops: 0, labels: 0, skipped: 10 });
    }
    assert.deepEqual([throwing, reads, writes, attempts], [0, 0, 0, 1]);
    assert.deepEqual(log.filter((row) => row.kind === "mismatch").map((row) => [row.at, row.why]), [
        ["/undoList", "readonly"], ["/undo", "accessor"], ["/boom/text", "accessor"],
        ["/counted", "accessor"], ["/setter", "accessor"], ["/frozen/text", "readonly"],
        ["/locked", "readonly"], ["/list", "readonly"], ["/nested", "accessor"],
        ["/trapped/text", "exception"],
    ]);
    assert.ok(!JSON.stringify(log).includes("private fixture"));
    assert.deepEqual(installed.update(empty), { ops: 1, labels: 0, skipped: 2 });
    assert.equal(root.good, "source", "the successful op was recorded once and reverts once");
}

// Undo has to follow the reverse application order, including when several
// edits share the same command list and hash intermediate versions of it.
{
    const file = "data/Map001.json", at = "/events/1/pages/0/list";
    const authored = [line("Alpha"), line("Beta"), line("Gamma"), { code: 0, parameters: [] }];
    const mapFiles = { [file]: JSON.stringify({ events: [null, { pages: [{ list: authored }] }] }) };
    const splice = (list, index, ...text) => ({
        op: "splice", at, index, remove: 1, was: LT.wasHash(list), insert: text.map(line),
    });
    const first = splice(authored, 2, "First G", "Second G");
    const afterFirst = [...authored.slice(0, 2), ...first.insert, authored[3]];
    const second = splice(afterFirst, 1, "First B", "Second B");
    const field = set(at + "/0/parameters/0", "Alpha", "First A");
    const afterField = [line(field.to), ...authored.slice(1)];
    const newFirst = splice(authored, 2, "New G", "Another G");
    const newField = { ...field, to: "New A" };

    function setup(ops) {
        const { g } = makeEngine(mapFiles, "MZ");
        const log = [];
        const installed = LT.install(g, live({ [file]: ops }), [], (row) => log.push(row));
        g.DataManager.loadDataFile("$dataMap", "Map001.json");
        return {
            list: () => listOf(g.$dataMap),
            update: (...next) => installed.update(live({ [file]: next })),
            mismatches: () => log.filter((row) => row.kind === "mismatch"),
        };
    }

    for (const [name, ops, expected] of [
        ["two splices", [first, second], ["Alpha", "First B", "Second B", "First G", "Second G"]],
        ["splice then set", [first, field], ["First A", "Beta", "First G", "Second G"]],
        ["set then splice", [field, splice(afterField, 2, "First G", "Second G")],
            ["First A", "Beta", "First G", "Second G"]],
    ]) {
        const game = setup(ops);
        assert.deepEqual(game.list().slice(0, -1).map((command) => command.parameters[0]), expected, name);
        assert.deepEqual(game.update(), { ops: 2, labels: 0, skipped: 0 }, name);
        assert.deepEqual(game.list(), authored, name);
        assert.deepEqual(game.mismatches(), [], name);
    }

    const replacement = setup([first, field]);
    assert.deepEqual(replacement.update(newFirst, newField), { ops: 4, labels: 0, skipped: 0 });
    assert.deepEqual(replacement.list(), [line("New A"), authored[1], ...newFirst.insert, authored[3]]);
    assert.deepEqual(replacement.mismatches(), []);

    const retained = setup([first, second, field]);
    assert.deepEqual(retained.update(first, second), { ops: 1, labels: 0, skipped: 0 });
    assert.deepEqual(retained.update(), { ops: 2, labels: 0, skipped: 0 });
    assert.deepEqual(retained.list(), authored);

    const mixed = setup([]);
    const readOnly = at + "/0/parameters/0";
    Object.defineProperty(mixed.list()[0].parameters, 0, { writable: false });
    const ordinary = set(at + "/1/parameters/0", "Beta", "New B");
    assert.deepEqual(mixed.update(field, ordinary), { ops: 1, labels: 0, skipped: 1 });
    assert.equal(mixed.list()[0].parameters[0], "Alpha");
    assert.equal(mixed.list()[1].parameters[0], "New B");
    assert.deepEqual(mixed.update(), { ops: 1, labels: 0, skipped: 0 });
    assert.deepEqual(mixed.list(), authored);
    assert.deepEqual(mixed.mismatches(), [
        { kind: "mismatch", file, at: readOnly, op: "set", why: "readonly", live: true },
    ]);

    const mixedUndo = setup([ordinary, field]);
    Object.defineProperty(mixedUndo.list()[0].parameters, 0, { writable: false });
    assert.deepEqual(mixedUndo.update(), { ops: 1, labels: 0, skipped: 1 });
    assert.equal(mixedUndo.list()[0].parameters[0], "First A");
    assert.equal(mixedUndo.list()[1].parameters[0], "Beta");
    assert.deepEqual(mixedUndo.mismatches(), mixed.mismatches());
}

// Draw-only pairing may read the value a game plugin exposes after loading.
// It keeps that game's accessor and leaves its source value intact.
{
    const file = "data/Skills.json", source = "合図が響く。";
    const { g } = makeEngine({ [file]: JSON.stringify({ description: source }) }, "MZ");
    const getter = () => source;
    g.DataManager.onLoad = (object) => {
        Object.defineProperty(object, "description", { configurable: true, get: getter });
    };
    const installed = LT.install(g, live({ [file]: [set("/description", source, "A signal sounds.")] }),
        sourceRanges, () => {}, { drawTime: true, schedule() {} });
    g.DataManager.loadDataFile("$dataSkills", "Skills.json");
    assert.equal(installed.swap(source), "A signal sounds.");
    assert.equal(Object.getOwnPropertyDescriptor(g.$dataSkills, "description").get, getter);
    assert.equal(g.$dataSkills.description, source);
}

// Root arrays have no owning slot to replace. A valid splice still applies
// and reverts in place, with preflight before a splice that cannot finish.
{
    const file = "data/Fixture.json", source = ["Alpha", "Beta"];
    const { g } = makeEngine({ [file]: JSON.stringify(source) }, "MZ");
    const installed = LT.install(g, empty, [], () => {});
    g.DataManager.loadDataFile("$dataFixture", "Fixture.json");
    const array = g.$dataFixture;
    const answer = live({ [file]: [
        { op: "splice", at: "", index: 0, remove: 1, was: LT.wasHash(source), insert: ["A1", "A2"] },
    ] });
    assert.deepEqual(installed.update(answer), { ops: 1, labels: 0, skipped: 0 });
    assert.equal(g.$dataFixture, array);
    assert.deepEqual(array, ["A1", "A2", "Beta"]);
    assert.deepEqual(installed.update(empty), { ops: 1, labels: 0, skipped: 0 });
    assert.deepEqual(array, source);

    Object.defineProperty(array, 1, { writable: false });
    assert.deepEqual(installed.update(answer), { ops: 0, labels: 0, skipped: 1 });
    assert.deepEqual(array, source);
}

// Parameter hooks use the same descriptor rules for authored JSON structs
// and for parameter objects already supplied by the engine.
{
    let calls = 0;
    const params = { locked: "source", good: '{"text":"source"}' };
    Object.defineProperties(params, {
        locked: { writable: false },
        access: { get() { calls++; return "source"; }, set() { calls++; } },
    });
    const manager = Object.create({ _parameters: { fixture: params } });
    const ops = ["/locked", "/access", "/good/text"].map((at) =>
        ({ ...set(at, "source"), op: "param", plugin: "Fixture" }));
    const skipped = [];
    assert.deepEqual(LT.applyParameters(manager, ops, (_, why) => skipped.push(why)), { applied: 1, skipped: 2 });
    assert.deepEqual(skipped, ["readonly", "accessor"]);
    assert.equal(calls, 0);
    assert.equal(params.good, '{"text":"Answer"}');
}

// The actual TextFit consumer can redraw a line held behind a getter when
// the publisher has an exact drawn row for it.
{
    const vm = require("node:vm");
    const file = "data/Skills.json";
    const { g } = makeEngine({ [file]: JSON.stringify({ message1: "合図が響く。" }) }, "MZ");
    const context = vm.createContext(g);
    vm.runInContext(`
        window = globalThis;
        var painted = [];
        var PluginManager = { parameters: () => ({ enabled: false }) };
        function Bitmap() {}
        Bitmap.prototype.drawText = function (text) { painted.push(text); };
        function Window_Base() { this.contents = new Bitmap(); }
        Window_Base.prototype.drawText = function (text) { this.contents.drawText(text); };
        Window_Base.prototype.refresh = function () { this.drawText($dataSkills.message1); };
        var battle = new Window_Base();
    `, context);
    vm.runInContext(fs.readFileSync(path.join(__dirname, "../assets/TranslatorTextFit.js"), "utf8"), context);
    const log = [];
    const installed = LT.install(g, empty, [], (row) => log.push(row));
    g.DataManager.loadDataFile("$dataSkills", "Skills.json");
    Object.defineProperty(g.$dataSkills, "message1", { get: () => "合図が響く。" });
    g.battle.refresh();
    assert.deepEqual(Array.from(g.painted), ["合図が響く。"]);
    const answer = live({ [file]: [set("/message1", "合図が響く。", "A signal sounds.")] },
        [{ v: 1, exact: ["合図が響く。", "A signal sounds."] }]);
    const dir = fs.mkdtempSync(path.join(os.tmpdir(), "rpgt-lt-drawn-"));
    try {
        const snapshot = path.join(dir, "translation.json");
        fs.writeFileSync(snapshot, JSON.stringify(empty));
        const poll = LT.watch(g, fs, snapshot, installed, empty, (row) => log.push(row), 0);
        fs.writeFileSync(snapshot, JSON.stringify(answer));
        assert.equal(poll(), true);
        assert.deepEqual(Array.from(g.painted), ["合図が響く。", "A signal sounds."]);
        assert.equal(g.$dataSkills.message1, "合図が響く。");
        assert.equal(log.find((row) => row.kind === "live").skipped, 1);
    } finally { fs.rmSync(dir, { recursive: true, force: true }); }
}

for (const kind of ["MV", "MZ"]) {
    const { g } = makeEngine(files, kind);
    const log = [];
    const installed = LT.install(g, translation, sourceRanges, (row) => log.push(row));
    g.DataManager.loadDataFile("$dataItems", "Items.json");
    g.DataManager.loadDataFile("$dataMap", "Map001.json");
    const itemsObject = g.$dataItems;
    assert.equal(g.$dataItems[1].description, "Restores HP", kind);
    // An event is running the list as it was loaded.
    const running = listOf(g.$dataMap);
    assert.equal(running.length, 6, kind);
    assert.equal(installed.swap("エーテル"), "エーテル", kind);

    const changed = installed.update(next);
    assert.deepEqual(changed, { ops: 5, labels: 1, skipped: 0 }, kind);
    // Applied to the objects the game holds: the same objects, new values.
    assert.equal(g.$dataItems, itemsObject, kind);
    assert.equal(g.$dataItems[1].description, "Restores health.", `${kind}: superseded`);
    assert.equal(g.$dataItems[2].description, "Restores mana.", kind);
    assert.equal(g.$dataItems[1].name, "ポーション", `${kind}: labels stay original`);
    const now = listOf(g.$dataMap);
    assert.deepEqual(now.filter((c) => c.code === 401).map((c) => c.parameters[0]),
        ["Welcome", "to the village.", "The door is north."], kind);
    assert.notEqual(now, running, `${kind}: the list is replaced, not changed under the event`);
    assert.equal(running.length, 6, kind);
    assert.equal(installed.swap("エーテル"), "Ether", `${kind}: a new label`);
    assert.equal(installed.swap("ポーション"), "Potion", kind);
    // A map loaded after the answer gets it at load.
    g.DataManager.loadDataFile("$dataMap", "Map002.json");
    assert.equal(listOf(g.$dataMap)[1].parameters[0], "A well.", kind);
    // The same version again changes nothing.
    assert.deepEqual(installed.update(next), { ops: 0, labels: 0, skipped: 0 }, kind);
    // A rebuild folds the live section into the operations: no change in memory.
    const folded = JSON.parse(JSON.stringify(next));
    folded.files = Object.assign({}, folded.files, folded.live.files);
    folded.labels = Object.assign({}, folded.labels, folded.live.labels);
    delete folded.live;
    assert.deepEqual(installed.update(folded), { ops: 0, labels: 0, skipped: 0 }, kind);
    assert.equal(g.$dataItems[2].description, "Restores mana.", kind);
    assert.deepEqual(log.filter((row) => row.kind === "mismatch"), [], kind);
}

// A changed original: a live operation that cannot apply is a mismatch.
{
    const { g } = makeEngine({ "data/Items.json": JSON.stringify([null, { id: 1, name: "x", description: "別" }]) }, "MZ");
    const log = [];
    const installed = LT.install(g, { v: 1, files: {}, labels: {} }, sourceRanges, (row) => log.push(row));
    g.DataManager.loadDataFile("$dataItems", "Items.json");
    const result = installed.update({ v: 1, files: {}, labels: {}, live: { files: {
        "data/Items.json": [{ op: "set", at: "/1/description", was: LT.wasHash("体力"), to: "HP" }] } } });
    assert.deepEqual(result, { ops: 0, labels: 0, skipped: 1 });
    assert.deepEqual(log.filter((row) => row.kind === "mismatch"),
        [{ kind: "mismatch", file: "data/Items.json", at: "/1/description", op: "set", live: true, why: "hash" }]);
    assert.equal(g.$dataItems[1].description, "別");
}

// The watcher: a rewritten file (temporary file renamed over it) is read
// once, applied, and its drawn rows handed to text fit before a redraw.
{
    const dir = fs.mkdtempSync(path.join(os.tmpdir(), "rpgt-lt-live-"));
    try {
        const file = path.join(dir, "rpgmrt-translation.japanese-english.json");
        fs.writeFileSync(file, JSON.stringify(translation));
        const { g, calls } = makeEngine(files, "MZ");
        const log = [];
        const installed = LT.install(g, translation, sourceRanges, (row) => log.push(row));
        g.DataManager.loadDataFile("$dataItems", "Items.json");
        const poll = LT.watch(g, fs, file, installed, translation, (row) => log.push(row), 0);
        assert.equal(poll(), false, "unchanged");
        const temp = file + ".tmp";
        fs.writeFileSync(temp, JSON.stringify(next));
        fs.renameSync(temp, file);
        assert.equal(poll(), true);
        assert.equal(g.$dataItems[2].description, "Restores mana.");
        assert.deepEqual(calls, [["apply", next.live.drawn], ["redraw", true]]);
        assert.equal(poll(), false, "read once");
        assert.deepEqual(log.filter((row) => row.kind === "live"),
            [{ kind: "live", ops: 3, labels: 1, skipped: 0 }]);
        // Only a new drawn row: handed over, redrawn without force.
        const more = JSON.parse(JSON.stringify(next));
        more.live.drawn.push({ v: 1, exact: ["冷たい。", "Cold."] });
        fs.writeFileSync(temp, JSON.stringify(more));
        fs.renameSync(temp, file);
        assert.equal(poll(), true);
        assert.deepEqual(calls.slice(2), [["apply", [more.live.drawn[1]]], ["redraw", false]]);
        // A broken file is reported once and the game keeps what it has.
        fs.writeFileSync(file, "{");
        assert.equal(poll(), false);
        assert.equal(log.filter((row) => row.kind === "error").length, 1);
        assert.equal(g.$dataItems[2].description, "Restores mana.");
        // Reloading a valid snapshot resets the failure latch.
        fs.writeFileSync(file, JSON.stringify(more));
        assert.equal(poll(), true);
        fs.truncateSync(file, 256 * 1024 * 1024 + 1);
        assert.equal(poll(), false);
        assert.match(log.at(-1).message, /256 MiB limit/);
        assert.equal(g.$dataItems[2].description, "Restores mana.");
    } finally {
        fs.rmSync(dir, { recursive: true, force: true });
    }
}

// Faults in our entry points are contained independently, and reporting
// fingerprints the same message once even across update and redraw.
{
    const { g } = makeEngine(files, "MZ");
    const log = [];
    const record = (row) => log.push(row);
    const error = new Error("private update failure");
    const installed = LT.install(g, empty, [], record, { drawTime: true, schedule() {} });
    const bad = { get files() { throw error; } };
    assert.deepEqual(installed.update(bad), { ops: 0, labels: 0, skipped: 0 });
    installed.update(bad);
    const fileKeys = installed.fileKeys;
    installed.fileKeys = () => { throw new Error("private refresh failure"); };
    assert.equal(installed.display.refresh(), 0);
    installed.fileKeys = fileKeys;
    assert.equal(installed.display.refresh(), 0);

    const swap = installed.display.display;
    installed.display.display = () => { throw new Error("private swap failure"); };
    assert.equal(installed.swap("λ label"), "λ label");
    installed.display.display = swap;
    assert.equal(installed.swap("λ label"), "λ label");

    const ranged = LT.install({}, { ...empty, labels: { "灯": { to: "Lamp" } } },
        new Proxy([[0, 0xffff]], { get() { throw error; } }), record);
    assert.equal(ranged.swap("灯."), "灯.");
    assert.equal(ranged.swap("灯"), "Lamp");

    const dir = fs.mkdtempSync(path.join(os.tmpdir(), "rpgt-lt-faults-"));
    try {
        const snapshot = path.join(dir, "translation.json");
        fs.writeFileSync(snapshot, JSON.stringify(empty));
        let failPoll = true, failDelivery = true, failRedraw = true;
        let applied = 0, redrawn = 0;
        const hooks = {
            apply(rows) { assert.equal(rows.length, 1); applied++; },
            redraw() {
                if (failRedraw) { throw new Error("private redraw failure"); }
                redrawn++;
            },
        };
        Object.defineProperty(g, "__rpgmrtLiveRows", { get() {
            if (failDelivery) { throw error; }
            return hooks;
        } });
        const fakeFs = { ...fs, statSync(name) {
            if (failPoll) { throw new Error("private poll failure"); }
            return fs.statSync(name);
        } };
        const poll = LT.watch(g, fakeFs, snapshot, installed, empty, record, 0);
        assert.equal(poll(), false);
        failPoll = false;
        fs.writeFileSync(snapshot, JSON.stringify(live({}, [{ v: 1, exact: ["灯", "Lamp"] }])));
        assert.equal(poll(), true);
        assert.equal(applied, 0);
        failDelivery = false;
        assert.equal(poll(), false);
        assert.equal(applied, 1);
        assert.equal(poll(), false);
        failRedraw = false;
        assert.equal(poll(), false);
        assert.deepEqual([applied, redrawn], [1, 1]);
        assert.deepEqual(log.filter((row) => row.kind === "error").map((row) => row.message),
            ["live update", "display refresh", "label swap", "label swap", "live poll", "live delivery"]);
        assert.ok(!JSON.stringify(log).includes("private "));
    } finally { fs.rmSync(dir, { recursive: true, force: true }); }
}

// Draw-only substitution keeps ordinary PIXI accessors and does not replace
// a game exception if rendering locks the field before cleanup.
{
    const error = new Error("fixture game renderer");
    let reads = 0, writes = 0;
    function Label() { this._text = "灯"; }
    Label.prototype.updateText = function (lock) {
        if (lock) {
            assert.equal(this._text, "Lamp");
            Object.freeze(this);
            throw error;
        }
        return "game drew";
    };
    const g = { PIXI: { Text: Label } };
    LT.install(g, { ...empty, labels: { "灯": { to: "Lamp" } } }, [], () => {});
    const frozen = Object.freeze(new Label());
    assert.equal(frozen.updateText(), "game drew");
    assert.equal(frozen._text, "灯");
    const accessor = new Label();
    let stored = "灯";
    Object.defineProperty(accessor, "_text", {
        get() { reads++; return stored; },
        set(value) { writes++; stored = value; },
    });
    assert.equal(accessor.updateText(), "game drew");
    assert.equal(stored, "灯");
    assert.deepEqual([reads, writes], [1, 2]);
    assert.throws(() => new Label().updateText(true), (caught) => caught === error);
    assert.equal(g.__rpgmrtDisplayContext.depth, 0);
}

// Live poll cadence: RPGMrtLoadTime.js watches every 500 ms, picks up a new
// answer within 600 ms, and does no file read when nothing changed.
{
    const vm = require("vm");
    const dir = fs.mkdtempSync(path.join(os.tmpdir(), "rpgt-lt-poll-"));
    const file = path.join(dir, "rpgmrt-translation.japanese-english.json");
    fs.writeFileSync(file, JSON.stringify(translation));
    const { g } = makeEngine(files, "MZ");
    g.PluginManager = {
        parameters(name) {
            if (name !== "RPGMrtLoadTime") return {};
            return {
                file,
                name: path.basename(file),
                ranges: JSON.stringify(sourceRanges),
                mode: "load_time",
            };
        },
    };
    let stats = 0;
    let reads = 0;
    const wrappedFs = {
        ...fs,
        statSync(target) {
            if (target === file) stats++;
            return fs.statSync(target);
        },
        readFileSync(target, enc) {
            if (target === file) reads++;
            return fs.readFileSync(target, enc);
        },
    };
    const timers = [];
    g.require = (name) => {
        if (name === "fs") return wrappedFs;
        return require(name);
    };
    g.process = { cwd: () => dir };
    g.console = console;
    g.setInterval = (cb, ms) => {
        assert.equal(ms, 500, "load-time live watcher must poll every 500 ms");
        const id = setInterval(cb, ms);
        timers.push(id);
        return id;
    };
    g.clearInterval = clearInterval;
    g.window = g;
    const source = fs.readFileSync(path.join(__dirname, "..", "assets", "RPGMrtLoadTime.js"), "utf8");
    vm.runInNewContext(source, g);
    assert.equal(timers.length, 1, "load-time plugin must register its 500 ms live watcher");
    g.DataManager.loadDataFile("$dataItems", "Items.json");
    assert.equal(g.$dataItems[2].description, "魔力を回復する");

    const started = Date.now();
    const temp = file + ".tmp";
    fs.writeFileSync(temp, JSON.stringify(next));
    fs.renameSync(temp, file);
    (async () => {
        try {
            let pickedUpAt = null;
            while (Date.now() - started < 2000) {
                if (g.$dataItems[2].description === "Restores mana.") {
                    pickedUpAt = Date.now() - started;
                    break;
                }
                await new Promise((resolve) => setTimeout(resolve, 25));
            }
            assert.ok(
                pickedUpAt !== null && pickedUpAt <= 600,
                "load-time live answer must be picked up within 600 ms, took " + pickedUpAt + " ms"
            );
            const readsAfter = reads;
            const statsBeforeQuiet = stats;
            await new Promise((resolve) => setTimeout(resolve, 650));
            assert.ok(stats > statsBeforeQuiet, "unchanged poll must still stat");
            assert.equal(reads, readsAfter, "unchanged poll must not read the translation file");
            console.log("load-time live fixtures passed");
        } finally {
            for (const id of timers) clearInterval(id);
            fs.rmSync(dir, { recursive: true, force: true });
        }
    })().catch((err) => {
        console.error(err);
        process.exit(1);
    });
}
