"use strict";
const assert = require("node:assert/strict");
const fs = require("node:fs");
const path = require("node:path");
const vm = require("node:vm");

const observer = fs.readFileSync(path.join(__dirname, "../assets/RPGMrtObserve.js"), "utf8");
const fitter = fs.readFileSync(path.join(__dirname, "../assets/TranslatorTextFit.js"), "utf8");
const engine = `
    window = globalThis;
    innerWidth = 800;
    innerHeight = 600;
    var Graphics = { width: 800, height: 600 };
    var PluginManager = { parameters: name => name === "TranslatorTextFit" ? params : observeParams };
    var Utils = { RPGMAKER_NAME: mz ? "MZ" : "MV", RMMZ: mz };
    var SceneManager = { _scene: { children: [] } };
    var paints = [];

    class Path2D {
        rect(x, y, width, height) { this.box = [x, y, width, height]; }
    }
    function canvasContext() {
        return class {
            constructor(canvas) { this.canvas = canvas; this.font = "16px sans-serif"; this.stack = []; }
            fillText(text, x, y, width) { paints.push(["fill", text, this.font, width, this.clipping]); }
            strokeText(text, x, y, width) { paints.push(["stroke", text, this.font, width, this.clipping]); }
            drawImage() {}
            clearRect() {}
            measureText(text) { return { width: text.length * parseFloat(this.font) / 2 }; }
            save() { this.stack.push([this.font, this.clipping]); }
            restore() { [this.font, this.clipping] = this.stack.pop(); }
            clip(path) { this.clipping = path.box; }
        };
    }
    var CanvasRenderingContext2D = canvasContext();
    var OffscreenCanvasRenderingContext2D = canvasContext();
    function canvas(Context = CanvasRenderingContext2D) {
        var target = { width: 600, height: 300 };
        target.context = new Context(target);
        return target;
    }
    class Bitmap {
        constructor() {
            this._canvas = canvas();
            this.context = this._canvas.context;
            this.width = 600;
            this.height = 300;
            this.fontSize = 20;
        }
        drawText(text, x, y) {
            this.context.strokeText(text, x, y + 18);
            this.context.fillText(text, x, y + 18);
        }
        measureTextWidth(text) { return text.length * 8; }
        blt(source, ...args) { this.context.drawImage(source._canvas, ...args); }
        clear() { this.context.clearRect(0, 0, this.width, this.height); }
    }
    class Window_Base {
        constructor() { this.contents = new Bitmap(); this.openness = 255; }
        drawTextEx(text, x, y) {
            if (mz) this.contents.drawText(text, x, y);
            else for (var i = 0; i < text.length; i++) this.contents.drawText(text[i], x + 8 * i, y);
        }
    }
    class PixiText {
        constructor(text, style) {
            this.text = text;
            this.canvas = canvas();
            this.context = this.canvas.context;
            this._style = style;
        }
        get text() { return this._text; }
        set text(value) { this._text = value; }
        updateText() {
            if (this._style) this.context.font = this._style.fontSize + "px sans-serif";
            this.context.fillText(this.text, this._style ? 0 : 5, 20);
        }
    }
    class BitmapText {
        constructor(text, mesh = false) {
            if (mesh) {
                this._fontName = "Fixture";
                this._fontSize = 20;
                this._activePagesMeshData = [];
            } else {
                this._font = { name: "Fixture", size: 20 };
                this._glyphs = [];
            }
            this.children = [];
            if (mz || mesh) { this._fontName = "Fixture"; this._text = text; }
            else this.text = text;
        }
        get text() { return this._text; }
        set text(value) { this._text = value; }
        updateText() {
            if (this._activePagesMeshData) {
                const size = this._fontSize;
                this._textWidth = this.text.length * size / 2;
                this._textHeight = size;
                this._activePagesMeshData[0] = {
                    total: 1, vertices: [0, 0, size / 2, 0, size / 2, size, 0, size],
                    mesh: { geometry: { getBuffer: () => ({ update() {} }) } },
                };
                return;
            }
            this._textWidth = this.text.length * this._font.size / 2;
            this._textHeight = this._font.size;
            this._glyphs = Array.from(this.text, (_, i) => ({
                parent: this, position: { x: i * this._font.size / 2 }, scale: { x: this._font.size, y: this._font.size },
            }));
        }
        addChild(child) { child.parent = this; this.children.push(child); }
        removeChild(child) { child.parent = null; this.children = this.children.filter(item => item !== child); }
    }
    class GraphicsMask {
        clear() {}
        beginFill() {}
        drawRect(...args) { this.box = args; }
        endFill() {}
    }
    var chars = {};
    for (var i = 32; i < 127; i++) chars[i] = {};
    BitmapText.fonts = { Fixture: { chars } };
    // Shaped like the real namespaces: pixi v4 (MV) keeps the class behind an
    // enumerable getter on PIXI.extras and answers PIXI.BitmapText with a
    // non-enumerable deprecation getter; pixi v5 (MZ) the other way round.
    // Reading a deprecated getter logs through console.warn, which the game
    // page reports as a popup, so the plugins must never touch one.
    var deprecationWarnings = [];
    function deprecated(owner, name, target) {
        Object.defineProperty(owner, name, { get() {
            deprecationWarnings.push(name);
            console.warn("Deprecation Warning: " + name);
            return target;
        } });
    }
    var PIXI = { Text: PixiText };
    if (mz) {
        PIXI.BitmapText = BitmapText;
        PIXI.BitmapFont = { available: BitmapText.fonts };
        PIXI.extras = {};
        deprecated(PIXI.extras, "BitmapText", BitmapText);
    } else {
        PIXI.extras = {};
        Object.defineProperty(PIXI.extras, "BitmapText", { enumerable: true, get: () => BitmapText });
        deprecated(PIXI, "BitmapText", BitmapText);
    }
    PIXI.Graphics = GraphicsMask;
    PIXI.TextMetrics = { measureText: (text, style) => ({
        maxLineWidth: text.length * style.fontSize / 2,
        height: style.fontSize,
    }) };

    var subscriptions = [];
    var records = [];
    class MutationObserver {
        constructor(callback) { this.callback = callback; }
        observe() { subscriptions.push(this); }
        disconnect() { subscriptions.splice(subscriptions.indexOf(this), 1); }
    }
    function mutations() {
        while (records.length) {
            var batch = records.splice(0);
            subscriptions.forEach(observer => observer.callback(batch));
        }
    }
    class Element {
        constructor(tag, props) {
            Object.assign(this, { nodeType: 1, tagName: tag, style: {}, parentElement: null }, props);
        }
        getBoundingClientRect() { return this.rect || { left: 0, top: 0, width: 100, height: 20 }; }
        append(child) {
            if (this.lastChild) this.lastChild.nextSibling = child;
            else this.firstChild = child;
            this.lastChild = child;
            child.parentElement = this;
            records.push({type: "childList", addedNodes: [child]});
            return child;
        }
    }
    class CharacterData {
        constructor(text) { this.nodeType = 3; this._data = text; }
        get data() { return this._data; }
        set data(text) { this._data = text; records.push({type: "characterData", target: this}); }
    }
    var body = new Element("BODY");
    var document = {
        body,
        title: "Fixture window title",
        documentElement: { contains(node) {
            while (node && node !== body) node = node.parentElement;
            return node === body;
        } },
        getElementsByTagName: tag => tag === "canvas" ? attachedCanvases : [],
        addEventListener() {}, removeEventListener() {},
    };
    var attachedCanvases = [];
    function attachCanvas(target) {
        Object.assign(target, new Element("CANVAS"), { getBoundingClientRect: Element.prototype.getBoundingClientRect });
        attachedCanvases.push(target);
    }
    var getComputedStyle = node => Object.assign({ display: "block", opacity: "1" }, node.style);
    var stockBlit = CanvasRenderingContext2D.prototype.drawImage;
`;

function runtime(mz, monitor, params = {}, fitterFirst = true, diagnosticWithoutFile = false, prelude = "") {
    const snapshots = [];
    let httpAttempts = 0;
    const context = vm.createContext({
        Buffer, mz, params, console: { log() {}, warn() {}, error() {} },
        observeParams: diagnosticWithoutFile ? { http: "true" } : {},
        process: { env: { RPGMRT_OBSERVE: monitor ? "fixture" : "",
            RPGMRT_DIAGNOSTIC: diagnosticWithoutFile ? "1" : "" }},
        XMLHttpRequest: function() {
            httpAttempts++;
            throw new Error("unexpected network request");
        },
        require() {
            return {
                readFileSync() { return "fixture"; },
                appendFileSync(name, line) {
                    if (diagnosticWithoutFile && name === "rpgmrt-observe.jsonl") throw new Error("read-only");
                    if (name === "rpgmrt-observe.jsonl") snapshots.push(JSON.parse(line));
                    if (name === "rpgmrt-observe-error.txt") assert.fail(line);
                },
            };
        },
        setInterval() {}, setTimeout(fn) { fn(); },
    });
    const run = (code, filename) => {
        const result = vm.runInContext(code, context, { filename });
        assert.equal(vm.runInContext("deprecationWarnings.join()", context), "",
            `${mz ? "MZ" : "MV"}: a plugin read a deprecated pixi getter`);
        return result;
    };
    run(engine, "engine.js");
    if (prelude) run(prelude, "js/plugins/prelude.js");
    if (fitterFirst) run(fitter, "js/plugins/TranslatorTextFit.js");
    run(observer, "js/plugins/RPGMrtObserve.js");
    if (!fitterFirst) run(fitter, "js/plugins/TranslatorTextFit.js");
    return { run, snapshots, httpAttempts: () => httpAttempts };
}

for (const mz of [false, true]) {
    const { run, snapshots } = runtime(mz, true);
    run(`
        var win = new Window_Base();
        var hidden = new Window_Base();
        var sprite = new Bitmap();
        var scratch = new Bitmap();
        var ownCanvas = canvas();
        var textureCanvas = canvas();
        var texture = { baseTexture: mz ? {resource: {source: textureCanvas}} : {source: textureCanvas},
            frame: { x: 0, y: 0, width: 500, height: 300 } };
        var text = new PIXI.Text("Pixi letters");
        var font = new BitmapText("Bitmap font letters");
        var deepSprite = { texture };
        for (var depth = 0; depth < 15; depth++) deepSprite = { children: [deepSprite] };
        SceneManager._scene.children.push(win, { visible: false, children: [hidden] },
            text, font, { bitmap: sprite }, deepSprite);
        win.contents.drawText("Bitmap letters", 4, 1);
        win.drawTextEx("Rich letters", 4, 26, 500);
        win.contents.context.fillText("Canvas fill on bitmap", 4, 75);
        win.contents.context.strokeText("Canvas stroke on bitmap", 4, 100);
        hidden.contents.context.fillText("Hidden parent canvas", 4, 75);
        hidden.contents.drawText("Hidden parent bitmap", 4, 108);
        attachCanvas(ownCanvas);
        ownCanvas.context.fillText("Canvas fill on owned canvas", 4, 40);
        ownCanvas.context.strokeText("Canvas stroke on owned canvas", 4, 65);
        ownCanvas.context.fillText("Canvas double pass", 4, 100);
        ownCanvas.context.strokeText("Canvas double pass", 4, 100);
        textureCanvas.context.fillText("PIXI sprite canvas", 4, 65);
        textureCanvas.context.fillText("Cropped sprite canvas", 520, 65);
        ownCanvas.context.fillText("Canvas erased", 4, 150);
        ownCanvas.context.clearRect(0, 120, 600, 30);
        ownCanvas.context.fillText("Canvas outside", 4, 600);
        var detached = canvas();
        detached.context.fillText("Detached scratch", 4, 40);
        var orphan = new Bitmap();
        orphan.drawText("Detached bitmap", 4, 40);
        text.updateText();
        font.updateText();
        scratch.context.fillText("Copied canvas", 4, 20);
        scratch.drawText("Copied bitmap", 4, 30);
        scratch.context.fillText("Cropped out of blit", 4, 180);
        sprite.blt(scratch, 0, 0, 600, 60, 0, 0, 600, 60);
        var offscreen = canvas(OffscreenCanvasRenderingContext2D);
        offscreen.context.strokeText("Copied offscreen canvas", 4, 40);
        sprite.context.drawImage(offscreen, 0, 100);
        var detachedPixi = new PIXI.Text("Copied Pixi canvas");
        detachedPixi.updateText();
        sprite.context.drawImage(detachedPixi.canvas, 0, 175);
        var div = body.append(new Element("DIV"));
        var domText = div.append(new CharacterData("Before change"));
        domText.data = "Visible HTML";
        body.append(new Element("INPUT", { placeholder: "Visible placeholder" }));
        body.append(new Element("TEXTAREA", { value: "Visible field value" }));
        body.append(new Element("DIV", { style: { opacity: 0 } })).append(new CharacterData("Hidden HTML"));
        body.append(new Element("INPUT", {value: "Hidden password", type: "password"}));
        body.append(new Element("DIV", { rect: {left: 1000, top: 1000, width: 20, height: 20} }))
            .append(new CharacterData("Outside viewport HTML"));
        mutations();
        RPGMrtObserve.flush(true);
    `, "/private/sample/js/plugins/FixturePlugin.js");
    const first = snapshots[0];
    assert.ok(first, "monitor sent a snapshot");
    const expected = {
        "Bitmap letters": "bitmap",
        "Rich letters": "bitmap",
        "Canvas fill on bitmap": "canvas",
        "Canvas stroke on bitmap": "canvas",
        "Canvas fill on owned canvas": "canvas",
        "Canvas stroke on owned canvas": "canvas",
        "Canvas double pass": "canvas",
        "PIXI sprite canvas": "canvas",
        "Pixi letters": "pixi-text",
        "Bitmap font letters": "bitmap-font",
        "Visible HTML": "dom",
        "Visible placeholder": "dom",
        "Visible field value": "dom",
        "Copied canvas": "offscreen",
        "Copied bitmap": "offscreen",
        "Copied offscreen canvas": "offscreen",
        "Copied Pixi canvas": "offscreen",
    };
    assert.equal(first.visible.length, Object.keys(expected).length, mz ? "MZ" : "MV");
    assert.deepEqual(first.window_title, { t: "Fixture window title", route: "window-title" });
    assert.deepEqual(Object.fromEntries(first.visible.map(row => [row.t, row.route])), expected);
    const output = JSON.stringify(first);
    assert.ok(!output.includes("/private/sample"));
    assert.deepEqual(first.visible.filter(row => [
        "Canvas fill on bitmap", "Pixi letters", "Bitmap font letters", "Visible HTML",
    ].includes(row.t)).map(row => row.plugin), Array(4).fill("FixturePlugin.js"));
    assert.ok(!first.lines.some(row => row.t === "Detached bitmap" || row.t.includes("Hidden parent")));
    run(`
        win.contents.clear();
        sprite.clear();
        font.text = "Pixi not updated yet";
        text.visible = false;
        div.style.visibility = "hidden";
        RPGMrtObserve.flush(true);
    `);
    assert.ok(!snapshots[1].visible.some(row => [
        "Bitmap letters", "Rich letters", "Pixi letters", "Copied canvas", "Copied Pixi canvas",
        "Visible HTML", "Pixi not updated yet",
    ].includes(row.t)), "clear or hide removes previously captured text");
    const regular = runtime(mz, false);
    assert.ok(regular.run("stockBlit === CanvasRenderingContext2D.prototype.drawImage && !RPGMrtObserve"));

    const backstop = JSON.stringify({ version: 1, exact: [
        ["Canvas source", "Canvas target"], ["Canvas target", "Do not chain"],
        ["Pixi source", "Pixi target"], ["Bitmap font source", "Bitmap font target"],
        ["Source without glyphs", "日本語"], ["DOM source", "DOM target"],
    ], patterns: [[["Counter ", 0, " left"], [0, " remaining"]]] });
    for (const [monitor, fitterFirst] of [[false, true], [true, true], [true, false]]) {
        const { run, snapshots } = runtime(mz, monitor, { backstop, enabled: false }, fitterFirst);
        const result = run(`
            var overlay = canvas();
            attachCanvas(overlay);
            overlay.context.fillText("Canvas source", 4, 20);
            overlay.context.strokeText("Canvas source", 4, 20);
            overlay.context.fillText("Counter 12 left", 4, 60, 400);
            var overlayText = new PIXI.Text("Pixi source");
            overlayText.updateText();
            var overlayFont = new BitmapText("Bitmap font source");
            overlayFont.updateText();
            var constrainedFont = new BitmapText("Source without glyphs");
            constrainedFont.updateText();
            SceneManager._scene.children.push(overlayText, overlayFont, constrainedFont);
            var dom = body.append(new Element("DIV")).append(new CharacterData(" DOM source "));
            var field = body.append(new Element("INPUT", { value: "DOM source", placeholder: "DOM source" }));
            var editable = body.append(new Element("DIV", { isContentEditable: true }))
                .append(new CharacterData("DOM source"));
            mutations();
            if (RPGMrtObserve) RPGMrtObserve.flush(true);
            JSON.stringify([paints.map(p => p[1]), overlayText.text, overlayFont.text, constrainedFont.text,
                dom.data, field.value, field.placeholder, editable.data, overlayText._text, overlayFont._text]);
        `);
        // Drawn translated (the paints and the pixi objects' own text), while
        // the game's reads of \`text\` get what it assigned.
        assert.deepEqual(JSON.parse(result), [
            ["Canvas target", "Canvas target", "12 remaining", "Pixi target"],
            "Pixi source", "Bitmap font source", "Source without glyphs",
            " DOM target ", "DOM source", "DOM source", "DOM source",
            "Pixi target", "Bitmap font target",
        ]);
        if (monitor) {
            const routed = Object.fromEntries(snapshots[0].visible.map(row => [row.t, row.route]));
            assert.equal(routed["Canvas target"], "canvas");
            assert.equal(routed["Pixi target"], "pixi-text");
            assert.equal(routed["Bitmap font target"], "bitmap-font");
            assert.equal(routed[" DOM target "], "dom");
            assert.equal(routed["DOM source"], "dom");
        }
    }
    for (const [monitor, fitterFirst] of [[false, true], [true, true], [true, false]]) {
        for (const floor of [8, 14]) {
            const translated = ["Canvas letters are long", "Pixi letters are long", "Atlas letters are long"];
            const backstop = JSON.stringify({ version: 1, exact: [
                ["Canvas source", translated[0]],
                ["Pixi source", translated[1]],
                ["Atlas source", translated[2]],
            ], patterns: [] });
            const { run, snapshots } = runtime(mz, monitor, { backstop, minFontSize: floor }, fitterFirst);
            const result = JSON.parse(run(`
                var overlay = canvas();
                attachCanvas(overlay);
                overlay.context.fillText("Canvas source", 4, 20, 35);
                var style = { fontSize: 20, wordWrap: true, wordWrapWidth: 35,
                    clone() { return {...this}; } };
                var overlayText = new PIXI.Text("Pixi source", style);
                overlayText.updateText();
                var atlasText = new BitmapText("Atlas source");
                atlasText._maxWidth = 35;
                atlasText.updateText();
                SceneManager._scene.children.push(overlayText, atlasText);
                if (RPGMrtObserve) RPGMrtObserve.flush(true);
                JSON.stringify([paints, overlayText._style.fontSize, atlasText._font.size,
                    atlasText._glyphs[0].scale, atlasText._glyphs[0].mask.box,
                    overlay.context.font, overlay.context.clipping]);
            `));
            const [draws, styleSize, atlasSize, scale, mask, fontAfter, clippingAfter] = result;
            const ratio = floor === 8 ? 1 : 0.70;
            draws.forEach((draw, i) => {
                assert.equal(draw[1], translated[i]);
                assert.equal(parseFloat(draw[2]), floor);
                if (i === 0 || ratio < 1) assert.equal(draw[3], translated[i].length * floor / 2 * ratio);
                assert.equal(draw[4][2], 35);
            });
            assert.equal(scale.x, floor * ratio);
            assert.equal(scale.y, floor);
            assert.equal(mask[2], 35);
            assert.equal(styleSize, 20);
            assert.equal(atlasSize, 20);
            assert.equal(fontAfter, "16px sans-serif");
            assert.equal(clippingAfter, null);
            if (monitor) {
                assert.equal(snapshots[0].overflow.length, 3);
                assert.ok(snapshots[0].overflow.every(row => row.size === floor && row.overflow.limits > 0.5));
            }
            assert.equal(run('atlasText._maxWidth = 400; atlasText.updateText(); atlasText.children.length'), 0);
            assert.deepEqual(JSON.parse(run(`
                var meshText = new BitmapText("Atlas source", true);
                meshText._maxWidth = 35;
                meshText.updateText();
                var page = meshText._activePagesMeshData[0];
                JSON.stringify([meshText._text, meshText._fontSize, page.vertices[2],
                    page.vertices[5], page.mesh.mask.box[2], meshText.text]);
            `)), [translated[2], 20, floor / 2 * ratio, floor, 35, "Atlas source"]);
        }
    }
}

// Diagnostic snapshots can carry raw stacks and require local file transport,
// including when the user's observer HTTP option otherwise permits fallback.
const diagnostic = runtime(true, true, {}, true, true);
diagnostic.run(`
    var localWindow = new Window_Base();
    SceneManager._scene.children.push(localWindow);
    localWindow.contents.drawText("Local-only stack", 4, 20);
    RPGMrtObserve.flush(true);
`);
assert.equal(diagnostic.httpAttempts(), 0);
// A game plugin that keeps Bitmap.prototype.drawText when it loads and
// compares it later (an integrity check). The boot guard, first in the list,
// replaces it once before the game's plugins load; text fit and the
// observer, installed after them, add their hooks to that one replacement,
// so the plugin still finds the function it kept. Both still see the draw.
const bootGuard = fs.readFileSync(path.join(__dirname, "../assets/RPGMrtBootGuard.js"), "utf8");
const integrityPlugin = `
    var integrity = { kept: Bitmap.prototype.drawText,
                      intact: function() { return Bitmap.prototype.drawText === this.kept; } };
`;
// A game plugin that wraps drawText after load: RPGT's hooks go on top of it.
const wrappingPlugin = `
    var gameDraws = 0;
    var gameDraw = Bitmap.prototype.drawText;
    Bitmap.prototype.drawText = function() { gameDraws++; return gameDraw.apply(this, arguments); };
`;
for (const mz of [false, true]) {
    const label = mz ? "MZ" : "MV";
    for (const [name, prelude, intact] of [
        ["boot guard first", bootGuard + integrityPlugin, true],
        ["game wrapper after load", bootGuard + integrityPlugin + wrappingPlugin, false],
    ]) {
        const { run, snapshots } = runtime(mz, true, {}, true, false, prelude);
        assert.equal(run("integrity.intact()"), intact, `${label} ${name}: identity`);
        run(`
            var win = new Window_Base();
            SceneManager._scene.children.push(win);
            win.contents.drawText("Bitmap letters", 4, 1);
            RPGMrtObserve.flush(true);
        `);
        const rows = snapshots[snapshots.length - 1].visible.map(row => [row.t, row.route]);
        assert.deepEqual(rows, [["Bitmap letters", "bitmap"]], `${label} ${name}: the observer sees the draw`);
        if (!intact) assert.equal(run("gameDraws"), 1, `${label} ${name}: the game's wrapper still runs`);
        // One shared replacement, whatever loads it first.
        assert.equal(run("Bitmap.__rpgmrtDrawText.version"), 1, label);
    }
}

// Change-only snapshots: 20 flushes of an unchanged screen send 1 snapshot,
// the 10 s beat (tick % 40 === 0) still fires, and a single-frame transitory
// draw between sends is still captured.
{
    const { run, snapshots } = runtime(true, true);
    run(`
        var win = new Window_Base();
        SceneManager._scene.children.push(win);
        win.contents.drawText("Static menu", 4, 10);
        for (var i = 0; i < 20; i++) RPGMrtObserve.flush(false);
    `);
    assert.equal(snapshots.length, 1, "20 unchanged flushes must send 1 snapshot");
    assert.equal(snapshots[0].tick, 1);

    // Next 20 unchanged flushes reach tick 40 (the liveness beat).
    run(`for (var i = 0; i < 20; i++) RPGMrtObserve.flush(false);`);
    assert.equal(snapshots.length, 2, "liveness beat must fire on tick 40");
    assert.equal(snapshots[1].tick, 40);

    // Transitory line drawn for a single frame between sends and cleared before
    // flush (restoring the same visible text) must still reach a snapshot.
    run(`
        win.contents.drawText("One-frame flash", 4, 40);
        win.contents.clear();
        win.contents.drawText("Static menu", 4, 10);
        RPGMrtObserve.flush(false);
    `);
    assert.equal(snapshots.length, 3, "transitory draw between sends must be sent");
    assert.ok(
        snapshots[2].drawn.some(d => d.t === "One-frame flash"),
        "snapshot must contain the transitory drawn line"
    );

    // Further unchanged flushes stay quiet.
    run(`for (var i = 0; i < 5; i++) RPGMrtObserve.flush(false);`);
    assert.equal(snapshots.length, 3, "unchanged flushes after transitory draw stay quiet");

    // Window title change or window move triggers a snapshot.
    run(`document.title = "Updated Title"; RPGMrtObserve.flush(false);`);
    assert.equal(snapshots.length, 4, "window title change must trigger a snapshot");
    run(`win.x = 64; RPGMrtObserve.flush(false);`);
    assert.equal(snapshots.length, 5, "window position change must trigger a snapshot");
}

// rpgmrt-observe-diag.txt caps periodic heartbeats at 256 KiB while still
// recording errors past the cap.
{
    const DIAG_CAP = 256 * 1024;
    let diagContent = "x".repeat(DIAG_CAP - 16);
    const context = vm.createContext({
        Buffer, mz: true, params: {}, console: { log() {}, warn() {}, error() {} },
        observeParams: {},
        process: { env: { RPGMRT_OBSERVE: "fixture", RPGMRT_DIAGNOSTIC: "" } },
        require() {
            return {
                readFileSync() { return "fixture"; },
                statSync(name) {
                    if (name === "rpgmrt-observe-diag.txt") return { size: Buffer.byteLength(diagContent, "utf8") };
                    throw Object.assign(new Error("ENOENT"), { code: "ENOENT" });
                },
                appendFileSync(name, line) {
                    if (name === "rpgmrt-observe-diag.txt") diagContent += line;
                },
            };
        },
        setInterval() {}, setTimeout(fn) { fn(); },
    });
    vm.runInContext(engine, context, { filename: "engine.js" });
    vm.runInContext(observer, context, { filename: "js/plugins/RPGMrtObserve.js" });
    vm.runInContext(`for (var i = 0; i < 80; i++) RPGMrtObserve.flush(false);`, context);
    assert.ok(
        Buffer.byteLength(diagContent, "utf8") <= DIAG_CAP,
        "periodic diag heartbeats must not exceed 256 KiB"
    );
    // An error is still written past the 256 KiB heartbeat cap.
    vm.runInContext(`
        SceneManager._scene = { get children() { throw new Error("forced-diag-error"); } };
        RPGMrtObserve.flush(false);
    `, context);
    assert.ok(diagContent.includes("forced-diag-error"), "errors must still be written past 256 KiB");
}
console.log("MV and MZ screen capture and substitution fixtures passed.");
