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
        [{ kind: "mismatch", file: "data/Items.json", at: "/1/description", op: "set", live: true }]);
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
