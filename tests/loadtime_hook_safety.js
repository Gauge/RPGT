"use strict";
const assert = require("node:assert/strict");
const fs = require("node:fs");
const path = require("node:path");
const vm = require("node:vm");

function sandbox(stubs, globals = {}) {
    const context = vm.createContext({
        console: { log() {}, warn() {}, error() {} },
        ...globals,
    });
    const run = (source) => vm.runInContext(source, context);
    run("window = globalThis;" + stubs);
    return {
        run,
        plugin(name) { run(fs.readFileSync(path.join(__dirname, "../assets", name + ".js"), "utf8")); },
    };
}

// A text node with a read-only data property can be added by a plugin. The
// browser reports a throw from MutationObserver or an unhandled rejection.
{
    const { run, plugin } = sandbox(String.raw`
        var PluginManager = { parameters: () => ({ enabled: false }) };
        var document = {};
        var pending = [], notify;
        function MutationObserver(callback) { notify = callback; }
        MutationObserver.prototype.observe = function () {};
        MutationObserver.prototype.takeRecords = function () {
            var records = pending;
            pending = [];
            return records;
        };
        function Bitmap() { this.width = 400; this.height = 80; }
        Bitmap.prototype.drawText = function () {};
        function Window_Base() { this.contents = new Bitmap(); }
        Window_Base.prototype.convertEscapeCharacters = function (text) { return text; };
        Window_Base.prototype.drawTextEx = function (text) { return this.convertEscapeCharacters(text); };
        function Window_ChoiceList() { Window_Base.call(this); }
        Window_ChoiceList.prototype = Object.create(Window_Base.prototype);
        var parent = { tagName: "DIV" };
        var locked = Object.freeze({ nodeType: 3, parentElement: parent, data: "DOM source" });
        var normal = { nodeType: 3, parentElement: parent, data: "DOM source" };
        var mutation = (target) => ({ type: "characterData", target });
    `);
    plugin("TranslatorTextFit");
    run(String.raw`
        window.__rpgmrtLiveRows.apply([
            { v: 1, exact: ["DOM source", "DOM answer"] },
            { v: 1, rich: ["\\C[2]選択", "\\C[2]Choice"] },
        ]);
    `);
    assert.doesNotThrow(() => run("notify([mutation(locked)])"));
    assert.equal(run("notify([mutation(normal)]); normal.data"), "DOM answer");
    // Rich drawing drains the pending observer records and replays them in
    // a microtask. Node fails this fixture on an unhandled rejection.
    assert.equal(run(String.raw`
        pending = [mutation(locked)];
        new Window_ChoiceList().drawTextEx("\\C[2]選択", 0, 0, 200);
    `), "\\C[2]Choice");
    assert.equal(run("pending.length"), 0);
}

// The monitor recursively walks an added subtree. A sufficiently deep DOM
// exceeds the JS stack inside its asynchronous callback.
{
    let diagnostics = 0;
    const { run, plugin } = sandbox(`
        var PluginManager = { parameters: () => ({}) };
        var document = {};
        var notify;
        function MutationObserver(callback) { notify = callback; }
        MutationObserver.prototype.observe = function () {};
    `, {
        process: { env: { RPGMRT_OBSERVE: "fixture" } },
        require: () => ({
            readFileSync: () => "fixture",
            statSync: () => ({ size: 0 }),
            appendFileSync(name, line) {
                if (name === "rpgmrt-observe-error.txt" && line.includes("DOM observation")) diagnostics++;
            },
        }),
        setInterval() {},
        setTimeout() {},
    });
    plugin("RPGMrtObserve");
    assert.doesNotThrow(() => run(`
        var child = null;
        for (let i = 0; i < 20000; i++) { child = { nodeType: 1, tagName: "DIV", firstChild: child }; }
        notify([{ type: "childList", addedNodes: [child] }]);
    `));
    assert.equal(diagnostics, 1);
}

// Diagnostics can fail while inspecting a game error passed to a browser
// event. A diagnostics failure must not escape as another browser error.
{
    let failures = 0;
    const { run, plugin } = sandbox(`
        var document = {};
        var SceneManager = {};
        var Graphics = {};
        var DataManager = {};
        function Bitmap() {}
        function WebAudio() {}
        var listeners = {};
        var addEventListener = (name, callback) => { listeners[name] = callback; };
        var gameError = { get message() { throw new Error("fixture error property failed"); } };
    `, {
        console: { error() { failures++; }, log() {}, warn() {} },
        process: { cwd: () => "/fixture", hrtime: () => [0, 0], env: {} },
        require(name) {
            return name === "fs" ? { existsSync: () => true, lstatSync: () => ({ isFile: () => true }),
                readFileSync: () => "{}", appendFileSync() {} } : require(name);
        },
    });
    plugin("RPGMrtBootGuard");
    assert.doesNotThrow(() => run("listeners.error({ error: gameError })"));
    assert.doesNotThrow(() => run("listeners.unhandledrejection({ reason: gameError })"));
    assert.equal(failures, 2);
}

// A transient filesystem error while appending diagnostics must stay
// inside the watchdog or deferred frame callback.
{
    let watchdog, deferred, now = 0, fail = false, failedWrites = 0;
    const writes = [];
    const { run, plugin } = sandbox(`
        var listener;
        var addEventListener = (_, fn) => { listener = fn; };
        var updates = 0;
        var SceneManager = { updateScene() { updates++; } };
        function Game_Interpreter() {}
        function Window_Message() {}
        function Window_ScrollText() {}
    `, {
        process: { cwd: () => "/fixture", versions: {},
            env: { RPGMRT_EXPLORER: '{"diagnostic":true,"totalMs":25000}' } },
        performance: { now: () => now },
        setInterval(callback) { watchdog = callback; },
        setTimeout(callback) { deferred = callback; },
        require(name) {
            return name === "fs" ? {
                existsSync: () => true, lstatSync: () => ({ isFile: () => true }),
                appendFileSync(_, row) {
                    if (fail) { failedWrites++; throw new Error("fixture filesystem write failed"); }
                    writes.push(JSON.parse(row).kind);
                },
            } : require(name);
        },
    });
    plugin("RPGMrtExplorer");
    run("listener()");
    now = 10001;
    fail = true;
    assert.doesNotThrow(watchdog);
    now = 20002;
    fail = false;
    watchdog();
    assert.ok(writes.includes("explore-alive"));
    now = 30000;
    const before = failedWrites;
    assert.equal(run("SceneManager.updateScene(); updates"), 1);
    fail = true;
    assert.doesNotThrow(deferred);
    assert.ok(failedWrites > before);
}
