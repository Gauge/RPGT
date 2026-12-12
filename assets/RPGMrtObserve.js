//=============================================================================
// RPGMrtObserve.js — live on-screen text feed for translation QA.
//
// While the game runs, every ~250 ms (and instantly on message, choice, and
// map change) this plugin records a JSON snapshot of visible engine and
// plugin text alongside command/choice provenance. The collector reads
// the resulting JSONL from the working copy.
//
// Two rules this file does not break:
//   1. It can never take the game down. Every hook is a thin try/catch
//      wrapper; the first unexpected throw disables the plugin, not the game.
//   2. If no collector is listening, the plugin goes quiet after a few
//      failures and costs essentially nothing.
//
// It writes only observer files and never shows anything to the player.
//=============================================================================

/*:
 * @target MZ MV
 * @plugindesc v1.3.6 Live screen-text feed for the RPGMrt translator QA tool.
 * @param enabled
 * @text Enabled
 * @type boolean
 * @default true
 * @param port
 * @text Collector port
 * @type number
 * @default 8732
 * @param interval
 * @text Poll interval (ms)
 * @type number
 * @default 250
 */

/* eslint-disable */
var _rpgmrtFs = null;
var _rpgmrtCapture = null;
try {
  _rpgmrtCapture = process.env.RPGMRT_OBSERVE;
  if (_rpgmrtCapture) _rpgmrtFs = require("fs");
} catch (e) {}
function _rpgmrtCapturing() {
  try {
    return !!_rpgmrtFs && !!_rpgmrtCapture &&
      _rpgmrtFs.readFileSync(".rpgmrt-observe-active", "utf8") === _rpgmrtCapture;
  } catch (e) {
    return false;
  }
}
function _rpgmrtFail(stage, e) {
  try {
    if (_rpgmrtCapturing()) {
      _rpgmrtFs.appendFileSync(
        "rpgmrt-observe-error.txt",
        "[v1] " + stage + ": " + String(e && e.stack ? e.stack : e) + "\n"
      );
    }
  } catch (e2) {}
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

var RPGMrtObserve = (function () {
try {
  "use strict";
  if (!_rpgmrtCapturing()) return null;

  // The editor loads plugins.js too, and a plugin that reaches for engine
  // classes the editor does not define would break the editor. Discriminate on
  // what is actually true in each: an editor window is titled "… RPG Maker
  // MZ/MV …", while a played game's title is its own (or, before the title
  // screen sets it, empty). This is deliberately NOT Utils.RMMVProjectId —
  // that flag is set by the MV *runtime*, so using it here disables the plugin
  // inside every MV game and enables it in the one place it is useless.
  try {
    var t = (typeof document !== "undefined" && document.title) || "";
    if (/RPG Maker (MZ|MV|VX)/i.test(t)) return null;
  } catch (e) {}
  if (typeof PluginManager === "undefined") return null;

  var params = {};
  try {
    params = PluginManager.parameters("RPGMrtObserve") || {};
  } catch (e) {
    params = {};
  }
  function pnum(name, dflt) {
    var v = Number(params[name]);
    return isFinite(v) && v > 0 ? v : dflt;
  }
  var enabled = params.enabled !== "false";
  var timer;
  var failCount = 0;
  var lastError = null;
  var tick = 0;
  var disabled = false;
  var INTERVAL = pnum("interval", 250);
  var DRAWN_CAP = 400;
  var SRC_CAP = 80;
  var LOG_CAP = 60;
  // Only the disposable diagnostic feed needs provenance stacks.
  var diagnostic = process.env.RPGMRT_DIAGNOSTIC === "1";
  var keepFullFeed = diagnostic || !!process.env.RPGMRT_EXPLORER;
  var sitesSeen = Object.create(null);
  var sitesCount = 0;
  var pendingSites = [];

  // A bounded "have I already reported this" set. The collector keeps a
  // permanent ledger, so the plugin only needs to stop re-sending the same
  // string on every poll; when the set fills it is dropped whole rather than
  // growing without limit inside a two-hour play session.
  function seenIn(map, key) {
    if (map[key]) return true;
    map[key] = 1;
    map._n = (map._n || 0) + 1;
    if (map._n > 5000) {
      for (var k in map) {
        if (k !== "_n") delete map[k];
      }
      map._n = 0;
    }
    return false;
  }

  // ------------------------------------------------------------- transport --
  // The filesystem is the primary transport: under NW.js require("fs") is
  // Node's fs, the game folder is a real directory, and appending lines that
  // the collector tails needs no ports, no CORS, and no assumptions about
  // networking under Proton. HTTP remains opt-in.
  var FS = null;
  try {
    if (typeof require === "function") FS = require("fs");
  } catch (e) {
    FS = null;
  }
  var FILE = params.file || "rpgmrt-observe.jsonl";
  var HTTP_ON = params.http === "true";
  var URL = "http://127.0.0.1:" + pnum("port", 8732) + "/feed";
  var MAX_BYTES = 8 * 1024 * 1024;
  var fileBytes = 0;
  var rotationSequence = 0;
  var rotating = false;
  var deferred = [];
  var deferredBytes = 0;
  var writeFailures = 0;
  if (FS) {
    try { fileBytes = FS.statSync(FILE).size; }
    catch (e) { /* first write creates it */ }
  }

  function writeSnapshot(line) {
    var size = Buffer.byteLength(line, "utf8");
    if (rotating) {
      if (deferredBytes + size > MAX_BYTES) return false;
      deferred.push({ line: line, size: size });
      deferredBytes += size;
      return true;
    }
    // Explorer coverage and diagnostics both read the whole feed after exit.
    if (keepFullFeed || fileBytes + size <= MAX_BYTES) {
      FS.appendFileSync(FILE, line);
      fileBytes += size;
      writeFailures = 0;
      return true;
    }
    if (size > MAX_BYTES) return false;
    // Leave the most recent complete snapshots for a reader between polls.
    var keep = Math.min(MAX_BYTES / 2, MAX_BYTES - size, fileBytes);
    var tail = typeof Buffer.alloc === "function" ? Buffer.alloc(keep) : new Buffer(keep);
    var retained = 0;
    if (keep) {
      var fd = FS.openSync(FILE, "r");
      try { retained = FS.readSync(fd, tail, 0, keep, fileBytes - keep); }
      finally { FS.closeSync(fd); }
    }
    var start = 0;
    if (keep < fileBytes) {
      while (start < retained && tail[start++] !== 10) { /* next row */ }
    }
    var end = retained;
    while (end > start && tail[end - 1] !== 10) end--;
    var row = typeof Buffer.from === "function" ? Buffer.from(line, "utf8") : new Buffer(line, "utf8");
    var compact = Buffer.concat([tail.slice(start, end), row]);
    var temp, output;
    for (var attempt = 0; ; attempt++) {
      temp = FILE + ".tmp-" + process.pid + "-" + Date.now() + "-" + rotationSequence++;
      try { output = FS.openSync(temp, "wx"); break; }
      catch (error) { if (error.code !== "EEXIST" || attempt >= 2) throw error; }
    }
    try {
      try { FS.writeFileSync(output, compact); }
      finally { FS.closeSync(output); }
    } catch (error) {
      try { FS.unlinkSync(temp); } catch (ignored) { /* best effort */ }
      throw error;
    }
    rotating = true;
    finishRotation(temp, compact.length, 0);
    return true;
  }

  function finishRotation(temp, size, attempt) {
    if (attempt && !_rpgmrtCapturing()) {
      try { FS.unlinkSync(temp); } catch (ignored) { /* best effort */ }
      rotating = false;
      deferred = [];
      deferredBytes = 0;
      return;
    }
    try {
      FS.renameSync(temp, FILE);
      fileBytes = size;
      writeFailures = 0;
    } catch (error) {
      var sharing = error.code === "EPERM" || error.code === "EBUSY" || error.code === "EACCES";
      if (sharing && attempt < 2) {
        // A reader or antivirus can briefly hold the destination on Windows.
        setTimeout(function () { finishRotation(temp, size, attempt + 1); }, 15 * (attempt + 1));
        return;
      }
      try { FS.unlinkSync(temp); } catch (ignored) { /* best effort */ }
      if (!sharing) writeFailed(error);
    }
    rotating = false;
    while (FS && !rotating && deferred.length) {
      var next = deferred.shift();
      deferredBytes -= next.size;
      writeLocal(next.line);
    }
  }

  function writeFailed(error) {
    lastError = String(error);
    if (error.code === "EEXIST") return;
    if (error.code !== "EROFS" && ++writeFailures < 3) return;
    FS = null;
    deferred = [];
    deferredBytes = 0;
    try { console.warn("RPGMrtObserve: could not write the monitor feed: " + lastError); }
    catch (ignored) { /* diagnostics must not interrupt the game */ }
  }

  function writeLocal(line) {
    try {
      return writeSnapshot(line);
    } catch (error) {
      writeFailed(error);
      return false;
    }
  }

  function send(payload) {
    if (disabled || !enabled) return;
    var line;
    try {
      line = JSON.stringify(payload) + "\n";
    } catch (e) {
      disabled = true; // unserializable: stop, do not spin
      return;
    }
    if (FS && writeLocal(line)) return;
    // The disposable diagnostic snapshots can contain bitmap stacks.
    if (!HTTP_ON || diagnostic) return;
    if (failCount >= 3 && Date.now() < (send._coolUntil || 0)) return;
    try {
      var xhr = new XMLHttpRequest();
      xhr.open("POST", URL, true);
      xhr.timeout = 1500;
      xhr.setRequestHeader("Content-Type", "text/plain;charset=UTF-8");
      xhr.onload = function () {
        failCount = 0;
      };
      xhr.onerror = xhr.ontimeout = function () {
        failCount++;
        if (failCount >= 3) send._coolUntil = Date.now() + 5000;
      };
      xhr.send(line);
    } catch (e) {
      HTTP_ON = false; // A missing XHR must not interrupt the local feed.
      if (!FS) disabled = true;
      lastError = String(e);
    }
  }

  // --------------------------------------------------- drawText capture --
  // Engine draws retain their window and glyph attribution. The lower-level
  // hooks supplement them when a plugin bypasses the engine renderer.
  var bitmapHooked = false;
  var engineDrawDepth = 0;
  var activeComment = null;
  var nextBitmapId = 0;
  var pendingOverflow = new Map();
  var wrappedLabel = null;
  var messageSources = [];
  var choiceSources = [];

  function drawWrappedLabel(bitmap, text, draw) {
    var previous = wrappedLabel;
    wrappedLabel = { bitmap: bitmap, text: text, seen: false };
    try { return draw(); }
    finally { wrappedLabel = previous; }
  }

  function recordOverflow(bitmap, record, cellWidth) {
    if (!enabled) return;
    var rows = pendingOverflow.get(bitmap);
    if (!rows) {
      rows = new Map();
      pendingOverflow.set(bitmap, rows);
    }
    var key = JSON.stringify(record);
    if (!rows.has(key)) {
      record.count = 1;
      if (cellWidth !== undefined) record.cellWidth = cellWidth;
      rows.set(key, record);
    }
  }

  function recordCompanion(bitmap, y, right, left) {
    var rows = pendingOverflow.get(bitmap);
    if (!rows) return;
    rows.forEach(function (row) {
      if (row.cellWidth === undefined || Math.abs(row.y - y) > 8 ||
          right - row.x < row.size * 2) return;
      var overlap = Math.min(row.x + row.cellWidth, right) - Math.max(row.x, left);
      row.overflow.cell = Math.max(row.overflow.cell, Math.round(overlap * 100) / 100);
    });
  }

  function engineDraw(draw, receiver, args) {
    engineDrawDepth++;
    try { return draw.apply(receiver, args); }
    finally { engineDrawDepth--; }
  }

  function hookBitmap() {
    if (bitmapHooked || typeof Bitmap === "undefined") return;
    bitmapHooked = true;
    var hooks = rpgmrtDrawTextHooks(Bitmap);
    if (!hooks) return;
    hooks.use(function (orig) {
      return function (text, x, y, maxWidth, maxHeight, align) {
          if (wrappedLabel && wrappedLabel.bitmap === this && wrappedLabel.seen) {
            return engineDraw(orig, this, arguments);
          }
          try {
            if (enabled) {
              var capturedText = text;
              if (wrappedLabel && wrappedLabel.bitmap === this) {
                wrappedLabel.seen = true;
                capturedText = wrappedLabel.text;
              }
              var id = this._rpgmrtObserveId || (this._rpgmrtObserveId = ++nextBitmapId);
              if (diagnostic && sitesCount < 2048 && typeof capturedText === "string" &&
                  capturedText.length > 1 && capturedText.length <= 4096 &&
                  pendingSites.length < 128) {
                var siteKey = id + "|" + capturedText;
                if (!sitesSeen[siteKey]) {
                  sitesSeen[siteKey] = true;
                  sitesCount++;
                  pendingSites.push({ b: this, t: capturedText, stack: String(new Error().stack || "").slice(0, 4096) });
                }
              }
              if (activeComment && typeof capturedText === "string" && capturedText.length <= 4096) {
                if (activeComment.length < 128) {
                  activeComment.push({ b: id, t: capturedText, x: x || 0, y: y || 0, s: this.fontSize || 0 });
                }
              }
              var visible = this._rpgmrtVisible || (this._rpgmrtVisible = Object.create(null));
              var position = x + "|" + y;
              if (visible[position] || (this._rpgmrtVisibleCount || 0) < DRAWN_CAP) {
                if (!visible[position]) this._rpgmrtVisibleCount = (this._rpgmrtVisibleCount || 0) + 1;
                visible[position] = { t: String(capturedText), x: x || 0, y: y || 0, s: this.fontSize || 0,
                  maxWidth: maxWidth, height: maxHeight, align: align };
              }
              var arr = this._rpgmrtDrawn;
              if (!arr) {
                // Tag on first draw, not only on bitmaps the plugin already knows
                // about. Text drawn onto a sprite's own bitmap — popup messages,
                // HUD readouts, damage numbers, cutscene captions — never passes
                // through a Window, so an observer that tags only window contents
                // cannot see it at all, and reports a screen full of text as empty.
                arr = this._rpgmrtDrawn = [];
              }
              // Re-checked every call rather than trusted: the two fields are always
              // created as a pair, but a bitmap tagged halfway by any future path
              // must degrade to one lost dedup key, not to silently no text at all.
              if (!this._rpgmrtSeen) this._rpgmrtSeen = Object.create(null);
              if (tagged.length < 2048 && !this._rpgmrtQueued) {
                // Queued once per flush, marked on the bitmap so the draw hook stays
                // O(1): this runs for every glyph of every frame.
                this._rpgmrtQueued = 1;
                tagged.push(this);
              }
              if (arr.length < DRAWN_CAP) {
                var dkey = capturedText + "|" + x + "|" + y;
                if (!this._rpgmrtSeen[dkey]) {
                  this._rpgmrtSeen[dkey] = 1;
                  arr.push({
                    t: String(capturedText),
                    x: Math.round(x || 0),
                    y: Math.round(y || 0),
                    s: this.fontSize || 0,
                  });
                }
              }
            }
          } catch (e) {
            /* never hurt the draw call */
          }
          var result = engineDraw(orig, this, arguments);
          if (enabled && this._canvas) try {
            if (!canvasBitmaps.has(this._canvas)) canvasBitmaps.set(this._canvas, this);
          } catch (e) {}
          return result;
      };
    });
    // Stock drawTextEx delegates everything to Bitmap.drawText. Scope the
    // guard to that actual renderer so direct Canvas2D calls from a plugin
    // replacing drawTextEx still have a fallback capture route.
    // A cleared bitmap holds new text, so its dedup set must start over —
    // otherwise text that leaves and comes back is never reported again. The
    // flag is consumed once per flush rather than per clear, which is what
    // keeps a 60 fps clear-and-redraw loop to one report per flush.
    if (Bitmap.prototype.clear) {
      var origClear = Bitmap.prototype.clear;
      Bitmap.prototype.clear = function () {
        try {
          pendingOverflow.delete(this);
          if (this._rpgmrtDrawn) this._rpgmrtStale = true;
          this._rpgmrtVisible = Object.create(null);
          this._rpgmrtVisibleCount = 0;
          this._rpgmrtLogicalMessage = false;
        } catch (e) {}
        return origClear.apply(this, arguments);
      };
    }
    if (Bitmap.prototype.clearRect) {
      var origClearRect = Bitmap.prototype.clearRect;
      Bitmap.prototype.clearRect = function (x, y, width, height) {
        var overflows = pendingOverflow.get(this);
        if (overflows) overflows.forEach(function (row, key) {
          if (row.x >= x && row.y >= y && row.x + row.box[0] <= x + width &&
              row.y + row.box[1] <= y + height) overflows.delete(key);
        });
        var visible = this._rpgmrtVisible;
        if (visible) for (var key in visible) {
          var row = visible[key];
          if (row.x >= x && row.x < x + width && row.y >= y && row.y < y + height) {
            delete visible[key];
            this._rpgmrtVisibleCount--;
          }
        }
        return origClearRect.apply(this, arguments);
      };
    }
    // The first refresh can paint the contents before the next scene walk.
    // Tag those draws with their window class as soon as the bitmap exists.
    if (typeof Window_Base !== "undefined" && Window_Base.prototype.createContents) {
      var origContents = Window_Base.prototype.createContents;
      Window_Base.prototype.createContents = function () {
        var r = origContents.apply(this, arguments);
        try {
          if (this.contents) {
            this.contents._rpgmrtOwner = winClass(this);
            this.contents._rpgmrtWindow = true;
            if (!(this.contents._rpgmrtDrawn instanceof Array)) {
              this.contents._rpgmrtDrawn = [];
              this.contents._rpgmrtSeen = Object.create(null);
            }
          }
        } catch (e) {}
        return r;
      };
    }
  }

  // ------------------------------------------------------- window walk --
  // Windows live in the scene's PIXI tree (MZ puts them under _windowLayer;
  // MV under windowLayer — walking children catches both plus stray windows
  // plugins add anywhere). Anything with a contents Bitmap is a window.
  function winClass(w) {
    try {
      return w.constructor ? w.constructor.name || "Window" : "Window";
    } catch (e) {
      return "Window";
    }
  }

  // A window's own text, straight from the engine state before rasterizing:
  // dialogue raw (escape codes intact), commands as a list, help as prose.
  function windowText(w) {
    var out = { open: (w.openness || 0) / 255 };
    try {
      if (w._textState && typeof w._textState.text === "string") out.text = w._textState.text;
      else if (typeof w._text === "string" && w._text) out.text = w._text;
      else if (typeof w._mainText === "string" && w._mainText) out.text = w._mainText;
      if (typeof w.commandName === "function" && typeof w.maxItems === "function") {
        var n = w.maxItems();
        if (n > 0 && n <= 64) {
          var items = [];
          for (var i = 0; i < n; i++) {
            try {
              items.push(String(w.commandName(i)));
            } catch (e) {
              items.push(null);
            }
          }
          if (items.some(function (s) {
            return s;
          })) out.items = items;
        }
        if (typeof w.index === "function") out.index = w.index();
      }
    } catch (e) {
      /* a plugin's odd window: report what we got */
    }
    return out;
  }

  // The live scene lives in SceneManager._scene. The engine exposes no public
  // `.scene` accessor — reading it yields undefined forever, which once made
  // the whole observer silently collect nothing. Prefer the real field and
  // keep a tolerant fallback for engine forks that publish one.
  function sceneNow() {
    try {
      if (typeof SceneManager === "undefined") return null;
      return SceneManager._scene || SceneManager.scene || null;
    } catch (e) {
      return null;
    }
  }

  // Keep raster evidence with the backing canvas, even before the bitmap or
  // texture is attached to the scene. Weak keys let temporary canvases die.
  var canvasRows = new WeakMap();
  var canvasBitmaps = new WeakMap();
  var pixiRows = new WeakMap();
  var pixiAssignments = new WeakMap();
  var pixiCanvases = new WeakMap();
  var domNodes = new Set();
  var domObserver;
  var attributed = new Map();
  var nextStackPeriod = 0;
  var stackBudget = 0;
  var pixiDrawDepth = 0;
  // Above zero while RPGMrt prepares or draws text for the screen; shared by
  // RPGMrt's plugins (text fit gives a PIXI text's `text` back as the game
  // assigned it outside this context).
  var displayContext = (function () {
    var host = typeof window !== "undefined" ? window : globalThis;
    var context = host.__rpgmrtDisplayContext;
    if (context && typeof context.depth === "number") return context;
    context = { depth: 0 };
    try {
      Object.defineProperty(host, "__rpgmrtDisplayContext",
        { value: context, configurable: true, writable: true });
    } catch (e) { host.__rpgmrtDisplayContext = context; }
    return context;
  })();

  function pluginFor(route, text) {
    var key = route + "|" + text;
    if (attributed.has(key)) return attributed.get(key);
    var now = Date.now();
    if (now >= nextStackPeriod) {
      stackBudget = 24;
      nextStackPeriod = now + 1000;
    }
    if (!stackBudget) return;
    stackBudget--;
    // Resolve locally. Only the basename is needed for local classification.
    var stack = String(new Error().stack || "");
    var pattern = /[\\/]js[\\/]plugins[\\/]([^\r\n\\/:?#]+\.js)(?:[?#][^\r\n:]*)?:\d+:/gi;
    var match;
    var plugin;
    while ((match = pattern.exec(stack))) {
      if (!/^(?:RPGMrt[^.]*|TranslatorTextFit)\.js$/i.test(match[1])) {
        try { plugin = decodeURIComponent(match[1]); }
        catch (e) { plugin = match[1]; }
        if (/[\\/\x00-\x1f]/.test(plugin)) plugin = undefined;
        break;
      }
    }
    if (attributed.size >= 2048) attributed.delete(attributed.keys().next().value);
    attributed.set(key, plugin);
    return plugin;
  }

  function displayText(text, route, receiver) {
    return typeof window !== "undefined" && window.__rpgmrtDisplayText ?
      window.__rpgmrtDisplayText(text, route, receiver) : text;
  }

  function overlaps(a, b) {
    return a.x < b.x + b.width && b.x < a.x + a.width &&
      a.y < b.y + b.height && b.y < a.y + a.height;
  }

  function canvasRect(canvas) {
    return { x: 0, y: 0, width: canvas.width, height: canvas.height };
  }

  function rasterSet(canvas) {
    var cache = canvasRows.get(canvas);
    if (!cache || cache.width !== canvas.width || cache.height !== canvas.height) {
      cache = { width: canvas.width, height: canvas.height, rows: new Map() };
      canvasRows.set(canvas, cache);
    }
    return cache.rows;
  }

  function existingRaster(canvas) {
    var cache = canvas && canvasRows.get(canvas);
    if (cache && cache.width === canvas.width && cache.height === canvas.height) return cache.rows;
  }

  function putRaster(canvas, row) {
    if (!overlaps(row, canvasRect(canvas))) return;
    var right = Math.min(canvas.width, row.x + row.width);
    var bottom = Math.min(canvas.height, row.y + row.height);
    row.x = Math.max(0, row.x);
    row.y = Math.max(0, row.y);
    row.width = right - row.x;
    row.height = bottom - row.y;
    var rows = rasterSet(canvas);
    var key = row.t + "|" + row.x + "|" + row.y;
    if (rows.size >= DRAWN_CAP && !rows.has(key)) rows.delete(rows.keys().next().value);
    rows.set(key, row);
  }

  function transformedRect(context, x, y, width, height) {
    var m = context.getTransform && context.getTransform();
    if (!m) return { x: Math.min(x, x + width), y: Math.min(y, y + height),
      width: Math.abs(width), height: Math.abs(height) };
    var x1 = m.a * x + m.c * y + m.e, x2 = m.a * width, x3 = m.c * height;
    var y1 = m.b * x + m.d * y + m.f, y2 = m.b * width, y3 = m.d * height;
    return { x: x1 + Math.min(0, x2) + Math.min(0, x3),
      y: y1 + Math.min(0, y2) + Math.min(0, y3),
      width: Math.abs(x2) + Math.abs(x3), height: Math.abs(y2) + Math.abs(y3) };
  }

  function captureRaster(context, text, x, y, maxWidth, style, fit) {
    if (!text.trim() || text.length > 4096 || !isFinite(x) || !isFinite(y) ||
        (maxWidth !== undefined && !(maxWidth > 0)) || context.globalAlpha === 0 ||
        context.globalCompositeOperation === "destination-out" ||
        (typeof style === "string" && /^(?:transparent|rgba\([^)]*,\s*0(?:\.0+)?\))$/.test(style))) return;
    var m = context.measureText(text);
    var width = Math.min(m.width, maxWidth === undefined ? Infinity : Number(maxWidth));
    var height = Number((/(\d+(?:\.\d+)?)px/.exec(context.font) || [0, 16])[1]);
    if (m.width && isFinite(m.actualBoundingBoxLeft) && isFinite(m.actualBoundingBoxRight) &&
        isFinite(m.actualBoundingBoxAscent) && isFinite(m.actualBoundingBoxDescent)) {
      var scale = width / m.width;
      x -= m.actualBoundingBoxLeft * scale;
      y -= m.actualBoundingBoxAscent;
      width = (m.actualBoundingBoxLeft + m.actualBoundingBoxRight) * scale;
      height = m.actualBoundingBoxAscent + m.actualBoundingBoxDescent;
    } else {
      var align = context.textAlign;
      if (align === "center") x -= width / 2;
      else if (align === "right" || (align === "end" && context.direction !== "rtl") ||
          (align === "start" && context.direction === "rtl")) x -= width;
      var baseline = context.textBaseline;
      if (baseline === "middle") y -= height / 2;
      else if (baseline !== "top" && baseline !== "hanging") y -= height;
    }
    var row = transformedRect(context, x, y, width, height);
    row.t = text;
    row.route = "canvas";
    row.plugin = pluginFor(row.route, text);
    if (fit) row.fit = fit;
    putRaster(context.canvas, row);
  }

  function copyRaster(context, args, rows) {
    var source = args[0];
    var crop = args.length === 9 ?
      { x: +args[1], y: +args[2], width: +args[3], height: +args[4] } : canvasRect(source);
    var i = args.length === 9 ? 5 : 1;
    var x = +args[i], y = +args[i + 1];
    var w = args.length > 3 ? +args[i + 2] : crop.width;
    var h = args.length > 3 ? +args[i + 3] : crop.height;
    if (!crop.width || !crop.height || !w || !h || context.globalAlpha === 0) return;
    var sx = w / crop.width, sy = h / crop.height;
    // A canvas may be drawn onto itself. Snapshot the source before copying.
    var copies = [];
    rows.forEach(function (row) {
      if (overlaps(row, crop)) copies.push(row);
    });
    copies.forEach(function (row) {
      var left = Math.max(row.x, crop.x), top = Math.max(row.y, crop.y);
      var right = Math.min(row.x + row.width, crop.x + crop.width);
      var bottom = Math.min(row.y + row.height, crop.y + crop.height);
      var dest = transformedRect(context, x + (left - crop.x) * sx, y + (top - crop.y) * sy,
        (right - left) * sx, (bottom - top) * sy);
      dest.t = row.t;
      dest.route = "offscreen";
      dest.plugin = row.plugin || pluginFor("offscreen", row.t);
      if (row.fit) dest.fit = row.fit;
      putRaster(context.canvas, dest);
    });
  }

  function hookCanvas(proto) {
    if (!proto) return;
    ["fillText", "strokeText"].forEach(function (name) {
      var orig = proto[name];
      if (typeof orig !== "function") return;
      proto[name] = function (text, x, y, maxWidth) {
        if (!enabled || engineDrawDepth || pixiDrawDepth || typeof text !== "string") {
          return orig.apply(this, arguments);
        }
        try {
          arguments[0] = text = displayText(text, "canvas", this);
        } catch (e) {}
        var context = this;
        var args = arguments;
        function capture(fit) {
          try { captureRaster(context, text, +x, +y, fit ? fit.box[0] : args[3],
            name === "fillText" ? context.fillStyle : context.strokeStyle, fit); } catch (e) {}
        }
        if (typeof window !== "undefined" && window.__rpgmrtCanvasFit) {
          return window.__rpgmrtCanvasFit(this, args, orig, capture);
        }
        var result = orig.apply(this, args);
        capture();
        return result;
      };
    });
    var drawImage = proto.drawImage;
    if (typeof drawImage === "function") proto.drawImage = function (source) {
      var result = drawImage.apply(this, arguments);
      if (enabled && !engineDrawDepth && !pixiDrawDepth) try {
        var rows = existingRaster(source);
        if (rows && rows.size) copyRaster(this, arguments, rows);
        var pixiNode = source && pixiCanvases.get(source);
        var pixi = pixiNode && pixiRows.get(pixiNode);
        if (pixi && pixi.t) {
          var area = canvasRect(source);
          area.t = pixi.t;
          area.plugin = pixi.plugin;
          if (typeof window !== "undefined" && window.__rpgmrtDisplayFit) {
            area.fit = window.__rpgmrtDisplayFit(pixiNode);
          }
          copyRaster(this, arguments, [area]);
        }
        var bitmap = source && canvasBitmaps.get(source);
        if (bitmap && bitmap._rpgmrtVisibleCount) {
          var bitmapDraws = bitmapRows(bitmap).map(function (row) {
            var width = bitmap.measureTextWidth ? bitmap.measureTextWidth(row.t) :
              (row.maxWidth || row.t.length * (row.s || 16));
            if (row.maxWidth > 0) width = Math.min(width, row.maxWidth);
            var x = row.x;
            if (row.align === "right") x += (row.maxWidth || width) - width;
            if (row.align === "center") x += ((row.maxWidth || width) - width) / 2;
            return { t: row.t, x: x, y: row.y, width: width, height: row.height || row.s || 16 };
          });
          copyRaster(this, arguments, bitmapDraws);
        }
      } catch (e) {}
      return result;
    };
    var clearRect = proto.clearRect;
    if (typeof clearRect === "function") proto.clearRect = function (x, y, width, height) {
      var result = clearRect.apply(this, arguments);
      if (enabled && !engineDrawDepth && !pixiDrawDepth) try {
        var rows = existingRaster(this.canvas);
        if (rows && rows.size) {
          var rect = transformedRect(this, +x, +y, +width, +height);
          rows.forEach(function (row, key) {
            if (row.x >= rect.x && row.y >= rect.y && row.x + row.width <= rect.x + rect.width &&
                row.y + row.height <= rect.y + rect.height) rows.delete(key);
          });
        }
      } catch (e) {}
      return result;
    };
  }

  function hookPixi(type, route) {
    if (!type || !type.prototype) return;
    var proto = type.prototype;
    var update = proto.updateText;
    var descriptor = Object.getOwnPropertyDescriptor(proto, "text");
    if (descriptor && descriptor.configurable && descriptor.set) {
      var set = descriptor.set;
      var get = descriptor.get;
      // What the game assigned, for a substituted text: the game's own reads
      // of `text` get it back; reads while drawing get the text on screen.
      var given = new WeakMap();
      descriptor.set = function (text) {
        var raw = text;
        if (enabled && typeof text === "string") try {
          text = displayText(text, route, this);
          var row = { t: text, route: route, plugin: pluginFor(route, text) };
          pixiAssignments.set(this, row);
          if (typeof update !== "function") pixiRows.set(this, row);
        } catch (e) {}
        if (raw !== text) given.set(this, { raw: raw, shown: text });
        else given.delete(this);
        return set.call(this, text);
      };
      if (get) descriptor.get = function () {
        var shown = get.call(this);
        var assigned = given.get(this);
        return (!displayContext.depth && assigned && assigned.shown === shown) ? assigned.raw : shown;
      };
      Object.defineProperty(proto, "text", descriptor);
    }
    if (typeof update === "function") proto.updateText = function () {
      pixiDrawDepth++;
      displayContext.depth++;
      try {
        if (enabled && descriptor && descriptor.set) try {
          var before = this.text;
          var known = pixiAssignments.get(this);
          // Pixi v5 BitmapText assigns _text directly in its constructor.
          if (typeof before === "string" && (!known || known.t !== before)) {
            var replaced = displayText(before, route, this);
            if (before !== replaced) this.text = before;
          }
        } catch (e) {}
        var result = update.apply(this, arguments);
        if (enabled) try {
          var text = this.text;
          var assigned = pixiAssignments.get(this);
          if (assigned && assigned.t === text) pixiRows.set(this, assigned);
          else if (typeof text === "string") {
            var observed = { t: text, route: route, plugin: pluginFor(route, text) };
            pixiAssignments.set(this, observed);
            pixiRows.set(this, observed);
          }
          if (route === "pixi-text" && this.canvas) pixiCanvases.set(this.canvas, this);
        } catch (e) {}
        return result;
      } finally { pixiDrawDepth--; displayContext.depth--; }
    };
  }

  function addDomCandidates(node) {
    if (!node || domNodes.size >= 4096) return;
    if (node.nodeType === 3 || (node.nodeType === 1 && /^(INPUT|TEXTAREA)$/.test(node.tagName))) {
      domNodes.add(node);
    }
    for (var child = node.firstChild; child; child = child.nextSibling) addDomCandidates(child);
  }

  function domAttribution(proto, name) {
    var desc = Object.getOwnPropertyDescriptor(proto, name);
    if (!desc || !desc.configurable || !desc.set) return;
    var original = desc.set;
    desc.set = function (text) {
      var result = original.call(this, text);
      if (enabled && typeof text === "string" && text.length <= 4096 && text.trim()) {
        try { pluginFor("dom", text); } catch (e) {}
      }
      return result;
    };
    Object.defineProperty(proto, name, desc);
  }

  function hookDom() {
    if (typeof document === "undefined" || typeof MutationObserver === "undefined") return;
    domObserver = new MutationObserver(function (mutations) {
      mutations.forEach(function (mutation) {
        try {
          if (mutation.type === "childList") {
            for (var i = 0; i < mutation.addedNodes.length; i++) addDomCandidates(mutation.addedNodes[i]);
          } else addDomCandidates(mutation.target);
        } catch (e) { _rpgmrtFail("DOM observation", e); }
      });
    });
    domObserver.observe(document, { subtree: true, childList: true, characterData: true,
      attributes: true, attributeFilter: ["value", "placeholder", "title"] });
    addDomCandidates(document.body);
    if (typeof Node !== "undefined") {
      domAttribution(Node.prototype, "textContent");
      domAttribution(Node.prototype, "nodeValue");
    }
    if (typeof CharacterData !== "undefined") domAttribution(CharacterData.prototype, "data");
    if (typeof HTMLElement !== "undefined") domAttribution(HTMLElement.prototype, "innerText");
    if (typeof HTMLInputElement !== "undefined") {
      domAttribution(HTMLInputElement.prototype, "placeholder");
    }
    if (typeof HTMLTextAreaElement !== "undefined") {
      domAttribution(HTMLTextAreaElement.prototype, "placeholder");
    }
  }

  function onScreenRect(rect, width, height) {
    return rect && rect.width > 0 && rect.height > 0 &&
      overlaps({ x: rect.left, y: rect.top, width: rect.width, height: rect.height },
        { x: 0, y: 0, width: width, height: height });
  }

  function domVisible(element, node) {
    if (!element || typeof window === "undefined" || !window.getComputedStyle) return false;
    for (var parent = element; parent; parent = parent.parentElement) {
      var style = window.getComputedStyle(parent);
      if (style.display === "none" || Number(style.opacity) === 0 ||
          (parent === element && /^(hidden|collapse)$/.test(style.visibility))) return false;
    }
    var rect;
    if (node && document.createRange) {
      var range = document.createRange();
      range.selectNodeContents(node);
      rect = range.getBoundingClientRect();
    } else rect = element.getBoundingClientRect();
    return onScreenRect(rect, window.innerWidth, window.innerHeight);
  }

  function collectDom(add, addCanvas) {
    if (!domObserver || !document.documentElement) return;
    domNodes.forEach(function (node) {
      if (!document.documentElement.contains(node)) { domNodes.delete(node); return; }
      if (node.nodeType === 3) {
        var element = node.parentElement;
        if (node.data && node.data.trim() && element &&
            !/^(SCRIPT|STYLE|TITLE|TEXTAREA|SELECT|OPTION|NOSCRIPT)$/.test(element.tagName) &&
            domVisible(element, node)) add({ t: node.data, route: "dom",
              plugin: attributed.get("dom|" + node.data) }, "DOM");
      } else if (!/^(password|hidden|file)$/.test(node.type) && domVisible(node)) {
        var text = node.value || node.placeholder;
        if (text) add({ t: text, route: "dom", plugin: attributed.get("dom|" + text) }, "DOM");
      }
    });
    if (document.getElementsByTagName) {
      var canvases = document.getElementsByTagName("canvas");
      for (var i = 0; i < canvases.length; i++) {
        var canvas = canvases[i];
        if (existingRaster(canvas) && domVisible(canvas)) addCanvas(canvas, "Canvas");
      }
    }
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

  function hookLowLevel() {
    if (typeof CanvasRenderingContext2D !== "undefined") hookCanvas(CanvasRenderingContext2D.prototype);
    if (typeof OffscreenCanvasRenderingContext2D !== "undefined") hookCanvas(OffscreenCanvasRenderingContext2D.prototype);
    if (typeof PIXI !== "undefined") {
      hookPixi(PIXI.Text, "pixi-text");
      hookPixi(bitmapTextClass(), "bitmap-font");
    }
    hookDom();
  }

  function trackBitmaps(scene, visible, windows, add, addCanvas) {
    function tagWindowBitmap(bitmap, cls, shown) {
      bitmap._rpgmrtOwner = cls;
      bitmap._rpgmrtWindow = true;
      if (shown) visible.add(bitmap);
    }
    // Name what owns every bitmap the scene shows, windows and sprites
    // alike, so text drawn outside a window is still reported as coming from
    // something a reader can identify rather than from "unknown".
    (function walk(node, windowClass) {
      if (!node || node.visible === false || node.worldVisible === false || node.renderable === false ||
          node.alpha === 0 || node.worldAlpha === 0) return;
      var kids = node.children || [];
      for (var i = 0; i < kids.length; i++) {
        var c = kids[i];
        try {
          if (!c) continue;
          var isWindow = c.contents instanceof Bitmap;
          var owner = isWindow ? winClass(c) : windowClass;
          if (c.visible === false || c.worldVisible === false || c.renderable === false ||
              c.alpha === 0 || c.worldAlpha === 0 || (isWindow && !visibleWindow(c))) continue;
          if (isWindow) {
            var contentsShown = c.contentsOpacity !== 0;
            tagWindowBitmap(c.contents, owner, contentsShown);
            if (contentsShown) {
              windows.push(c);
              // Stock windows attach contents through a cropped sprite. Use
              // the window itself for plugins that provide only a bitmap.
              if (!c._contentsSprite && !c._windowContentsSprite) addCanvas(c.contents._canvas, owner);
            }
            if (!(c.contents._rpgmrtDrawn instanceof Array)) {
              c.contents._rpgmrtDrawn = [];
              c.contents._rpgmrtSeen = Object.create(null);
            }
            if (c.contentsBack instanceof Bitmap) {
              tagWindowBitmap(c.contentsBack, owner, contentsShown);
              if (contentsShown && !c._contentsBackSprite) addCanvas(c.contentsBack._canvas, owner);
            }
          }
          var b = c.bitmap, texture = c.texture;
          var base = texture && texture.baseTexture;
          var canvas = base && ((base.resource && base.resource.source) || base.source);
          if (b instanceof Bitmap) {
            var bitmapShown = !existingRaster(b._canvas) || pixiOnScreen(c);
            if (owner) tagWindowBitmap(b, owner, bitmapShown);
            else {
              b._rpgmrtOwner = winClass(c);
              if (bitmapShown) visible.add(b);
            }
            if (bitmapShown && canvas !== b._canvas) addCanvas(b._canvas, b._rpgmrtOwner);
          }
          var text = pixiRows.get(c);
          if ((text || existingRaster(canvas)) && pixiOnScreen(c)) {
            if (text) {
              if (typeof window !== "undefined" && window.__rpgmrtDisplayFit) {
                text.fit = window.__rpgmrtDisplayFit(c);
              }
              add(text, winClass(c));
            } else addCanvas(canvas, winClass(c), texture.frame);
          }
          walk(c, owner);
        } catch (e) {}
      }
    })(scene);
  }

  function pixiOnScreen(node) {
    if (!node.getBounds || typeof Graphics === "undefined") return true;
    var rect = node.getBounds(true);
    return rect.width > 0 && rect.height > 0 &&
      overlaps(rect, { x: 0, y: 0, width: Graphics.width, height: Graphics.height });
  }

  // ------------------------------------------------------ source capture --
  // Polling can only see text that happens to be on screen at the moment it
  // looks, and text drawn one glyph per call never exists as a string at all.
  // Both problems have the same answer: listen where the text *originates*
  // instead of where it lands. The event interpreter runs every message the
  // game shows, and it knows exactly which event and which command is running.
  // Reading the string out of the command list captures it before it is
  // rasterized — so a line that lives for 100 ms is still caught — and it
  // arrives as it is stored in the data file, escape codes intact, which is
  // what makes it findable and translatable afterwards.
  var pendingSrc = [];
  var pendingScripts = [];
  var pendingComments = [];
  var srcSeen = Object.create(null);
  var pendingLog = [];
  var logSeen = Object.create(null);

  // Every bitmap that drew something since the last flush. Cleared each flush
  // once it has been drained, so it holds only live text and cannot grow over
  // a long session — which is what made the original "tag the windows we know
  // about" scheme unsafe to widen to every bitmap in the game.
  var tagged = [];

  // Command codes whose parameters hold text the player reads.
  var TEXT_CODES = {
    101: "show_text",
    102: "choices",
    105: "scroll_text",
    355: "script",
    356: "plugin_command",
    656: "plugin_command",
  };

  // Which event is running, as the engine already tracks it. MV/MZ maintain
  // _eventInfo for exactly this purpose (it is what the error dialog prints),
  // so it is the most trustworthy source of "where did this come from".
  function interpWhere(it) {
    var o = {};
    try {
      var info = it._eventInfo;
      if (info) {
        if (info.eventType) o.kind = info.eventType;
        if (info.mapId) o.map = info.mapId;
        if (info.eventId) o.event = info.eventId;
        if (info.page) o.page = info.page;
        if (info.commonEventId) o.common = info.commonEventId;
        if (info.troopId) o.troop = info.troopId;
      }
      if (!o.map && it._mapId) o.map = it._mapId;
      if (!o.event && it._eventId) o.event = it._eventId;
      if (!o.common && it._commonEventId) o.common = it._commonEventId;
      if (!o.kind) o.kind = o.common ? "common_event" : "event";
      if (!o.map && typeof $gameMap !== "undefined" && $gameMap && $gameMap.mapId) {
        o.map = $gameMap.mapId();
      }
    } catch (e) {}
    return o;
  }

  // A Show Text command is the header; its lines follow as code 401. Read the
  // whole block, or the observer reports an empty message.
  function showTextLines(it, index, code) {
    var lines = [];
    try {
      var list = it._list || [];
      for (var i = index + 1; i < list.length && lines.length < 24; i++) {
        var c = list[i];
        if (!c) continue;
        if (c.code === code) {
          var p = c.parameters && c.parameters[0];
          lines.push({ text: p == null ? "" : String(p), index: i });
        } else {
          break;
        }
      }
    } catch (e) {}
    return lines;
  }

  // Observe the source for the entire Script command at its head index.
  function literals(js) {
    var out = [];
    try {
      var re = /(["'])((?:\\.|(?!\1)[^\\])*)\1/g;
      var m;
      while ((m = re.exec(js)) !== null && out.length < 12) {
        var v = m[2];
        if (v && v.length > 1) {
          out.push(v.replace(/\\\\/g, "\\"));
        }
      }
    } catch (e) {}
    return out;
  }

  function recordCommand(it, cmd) {
    var kind = TEXT_CODES[cmd.code];
    var p = cmd.parameters || [];
    var texts = [];
    var i;
    var last = it._index;
    if (cmd.code === 355) {
      var script = p[0] || "";
      var list = it._list || [];
      while (list[last + 1] && list[last + 1].code === 655) {
        var continuation = list[++last].parameters || [];
        script += "\n" + (continuation[0] || "");
      }
      texts = literals(script);
    } else if (cmd.code === 101 || cmd.code === 105) {
      var lineCode = cmd.code === 101 ? 401 : 405;
      var origin = interpWhere(it);
      messageSources = [];
      var lines = showTextLines(it, it._index, lineCode);
      for (i = 0; i < lines.length && pendingSrc.length < SRC_CAP; i++) {
        var line = lines[i];
        var location = {};
        Object.keys(origin).forEach(function (key) { location[key] = origin[key]; });
        location.cmd = line.index;
        location.code = lineCode;
        if (line.text) {
          var row = { k: kind, t: line.text, w: location };
          pendingSrc.push(row);
          messageSources[i] = row;
        }
      }
      return;
    } else if (cmd.code === 102) {
      var arr = p[0];
      if (arr && arr.length) {
        for (i = 0; i < arr.length && texts.length < 40; i++) texts.push(String(arr[i]));
      }
    } else {
      for (i = 0; i < p.length && texts.length < 12; i++) {
        if (typeof p[i] !== "string") continue;
        texts.push(p[i]);
      }
    }
    var where = interpWhere(it);
    where.cmd = it._index;
    if (last > where.cmd) where.cmd_end = last;
    where.code = cmd.code;
    if (cmd.code === 102) choiceSources = texts.map(function (text) { return { t: text, w: where }; });
    if (cmd.code === 355 && pendingScripts.length < SRC_CAP) pendingScripts.push(where);
    for (i = 0; i < texts.length; i++) {
      var t = texts[i];
      if (!t || seenIn(srcSeen, JSON.stringify(where) + "|" + t)) continue;
      if (pendingSrc.length >= SRC_CAP) return;
      pendingSrc.push({ k: kind, t: t, w: where });
    }
  }

  // Only draws made synchronously inside command108 are evidence. Co-occurrence
  // in a periodic snapshot can attribute an unrelated window to a comment.
  function commentOrigin(it) {
    var list = it._list || [];
    var where = interpWhere(it);
    where.cmd = it._index;
    var lines = [];
    var i = where.cmd;
    do {
      var p = list[i] && list[i].parameters;
      if (lines.length >= 24 || !p || typeof p[0] !== "string" || p[0].length > 4096) {
        return null;
      }
      lines.push(p[0]);
      i++;
    } while (list[i] && list[i].code === 408);
    return { where: where, lines: lines, draws: [] };
  }

  function recordComment(observed) {
    // The other lines may be developer notes. Only their digest travels.
    var where = observed.where;
    where.source = require("crypto").createHash("sha256")
      .update(JSON.stringify(observed.lines)).digest("hex");
    where.draws = assemble(observed.draws).map(function (line) { return line.t; });
    if (pendingComments.length < 32) pendingComments.push(where);
  }

  function hookInterpreter() {
    if (typeof Game_Interpreter === "undefined") return;
    var orig = Game_Interpreter.prototype.executeCommand;
    if (!orig) return;
    Game_Interpreter.prototype.executeCommand = function () {
      var previous = activeComment;
      var observed = null;
      activeComment = null;
      try {
        var cmd = this.currentCommand ? this.currentCommand() : null;
        if (enabled && cmd && TEXT_CODES[cmd.code]) recordCommand(this, cmd);
        if (enabled && cmd && cmd.code === 108 && pendingComments.length < 32) {
          observed = commentOrigin(this);
          if (observed) activeComment = observed.draws;
        }
      } catch (e) {
        /* never stop the game from running its event */
      }
      try {
        var result = orig.apply(this, arguments);
        if (observed && observed.draws.length) {
          try {
            recordComment(observed);
          } catch (e) {
            _rpgmrtFail("comment observation", e);
          }
        }
        return result;
      } finally {
        activeComment = previous;
      }
    };
  }

  // The battle log is the other way text reaches the screen without being a
  // message: a script pushes a line, it scrolls away seconds later. Hooking
  // addText catches the engine's own lines and hand-written pushes alike, with
  // escape codes intact and the same reliability as the interpreter hook.
  function hookBattleLog() {
    if (typeof Window_BattleLog === "undefined") return;
    var orig = Window_BattleLog.prototype.addText;
    if (!orig) return;
    Window_BattleLog.prototype.addText = function (text) {
      try {
        if (enabled && text && !seenIn(logSeen, String(text)) && pendingLog.length < LOG_CAP) {
          pendingLog.push(String(text));
        }
      } catch (e) {}
      return orig.apply(this, arguments);
    };
  }

  // Re-join runs that were drawn one character at a time.
  //
  // Per-glyph renderers — character-by-character reveals, bitmap fonts, the
  // smooth battle log — call drawText once per character. The feed then holds
  // 'テ','ス','ト','表' as four separate strings: nobody can read that, and no
  // search for the word finds the data file that holds it. Characters sitting
  // on one baseline that touch each other are joined back into the line the
  // player sees, keeping the left-most position and the font size.
  // The diagnostics marker, as the reader of this feed spells it: the fake
  // translator's answer is the head and up to 12 letters of id, truncated to
  // one more character than a label of three or fewer.
  var MARKER_HEAD = "⟦EN⟧";
  var MARKER_ID = 12;

  // True when a drawn run stops inside a marker: an unclosed head, or an id of
  // A-P that the next piece can still lengthen.
  function markerOpen(text) {
    var at = text.lastIndexOf("⟦");
    if (at < 0) return false;
    var tail = text.slice(at);
    if (MARKER_HEAD.slice(0, tail.length) === tail) return true;
    if (tail.slice(0, MARKER_HEAD.length) !== MARKER_HEAD) return false;
    var id = tail.slice(MARKER_HEAD.length);
    return id.length > 0 && id.length < MARKER_ID && /^[A-P]+$/.test(id);
  }

  function assemble(items) {
    var groups = Object.create(null);
    var order = [];
    var i, it, key;
    for (i = 0; i < items.length; i++) {
      key = items[i].b;
      if (!groups[key]) {
        groups[key] = [];
        order.push(key);
      }
      groups[key].push(items[i]);
    }
    var lines = [];
    for (var g = 0; g < order.length; g++) {
      var arr = groups[order[g]].slice();
      arr.sort(function (a, b) {
        return a.y !== b.y ? a.y - b.y : a.x - b.x;
      });
      var cur = null;
      for (i = 0; i < arr.length; i++) {
        it = arr[i];
        if (cur) {
          var size = cur.s || 24;
          var sameRow = Math.abs(it.y - cur.y) <= 1;
          // A run that stops inside the diagnostics marker is not a line: the
          // answer was cut mid-marker, so what follows it on this baseline
          // belongs to it however far it sits.
          var open = markerOpen(cur.t);
          // Compare consecutive positions. Estimating from the first glyph
          // accumulates error across full-width and proportional text.
          var near = open ? it.x >= cur.x
            : it.x - cur.lastX <= Math.max(4, Math.max(size, it.s || 24) * 1.4);
          if (sameRow && near && cur.t.length < 400
              && (open || (cur.glyph && singleGlyph(it.t) && it.x > cur.lastX))) {
            // A piece of several characters stands where its own width does.
            cur.lastX = it.x + (open ? (it.s || 24) * Math.min(it.t.length, 64) : 0);
            cur.t += it.t;
            continue;
          }
        }
        cur = { w: it.w, bitmap: it.bitmap, t: it.t, x: it.x, y: it.y, s: it.s, route: it.route,
          lastX: it.x, glyph: singleGlyph(it.t) };
        lines.push(cur);
      }
    }
    return lines.map(function (line) {
      return { w: line.w, bitmap: line.bitmap, t: line.t, x: line.x, y: line.y, s: line.s, route: line.route };
    });
  }

  // ------------------------------------------------------------- tick ----
  // MV 1.5 can ship with a Chromium runtime that predates Array.from,
  // Array.find, and Object.values.
  function singleGlyph(text) {
    return text.length === 1 || (text.length === 2 && /^[\uD800-\uDBFF][\uDC00-\uDFFF]$/.test(text));
  }

  function bitmapRows(bitmap) {
    var rows = bitmap._rpgmrtVisible || {};
    return Object.keys(rows).map(function (key) { return rows[key]; });
  }

  function visibleWindow(w) {
    return w.visible !== false && w.worldVisible !== false && w.openness > 0;
  }

  function windowLines(w, cls, info) {
    var out = [];
    var add = function (text, origin, kind, raster, expanded) {
      if (text && out.length < 80) {
        out.push({ t: text, window: kind, cls: cls, w: origin, raster: raster, expanded: expanded, route: "bitmap" });
      }
    };
    var drawn = bitmapRows(w.contents).map(function (row) {
      return { b: 0, w: cls, t: row.t, x: row.x, y: row.y, s: row.s };
    });
    if (drawn.length && cls === "Window_Message" && w._textState && info.text) {
      // MV 1.6 and MZ 1.3 rasterize the converted state, which may include
      // replacements from TextFit. The raw Game_Message buffer is event data.
      var logical = typeof w._textState._ttfUnwrapped === "string" ? w._textState._ttfUnwrapped : info.text;
      w.contents._rpgmrtLogicalMessage = true;
      var lines = logical.split("\n");
      var raw = typeof $gameMessage !== "undefined" && $gameMessage && $gameMessage._texts;
      lines.forEach(function (text, i) {
        var source = messageSources[i];
        var expanded = source && raw && raw.length === lines.length && raw[i] === source.t &&
          /\\[VNP]\[\d+\]|\\G(?![A-Za-z])/i.test(source.t) && source.t !== text;
        add(text, source && (source.t === text || expanded) ? source.w : undefined,
          "message window", undefined, expanded ? true : undefined);
      });
      return out;
    }
    if (w.contents._rpgmrtLogicalMessage) return out;
    var kind = /Message|ScrollText/.test(cls) ? "message window" :
      (/BattleLog/.test(cls) ? "battle log" : "menu");
    assemble(drawn).forEach(function (row) {
      var origin;
      if (/ChoiceList/.test(cls)) {
        for (var i = 0; i < choiceSources.length; i++) {
          if (choiceSources[i].t === row.t) { origin = choiceSources[i]; break; }
        }
      }
      add(row.t, origin && origin.w, kind, true);
    });
    return out;
  }

  function collect() {
    var scene = sceneNow();
    if (!scene) return null;
    var visibleBitmaps = new Set();
    var visibleWindows = [];
    var lowLevel = new Map();
    var lowLevelOverflow = new Map();
    function add(row, owner) {
      if (!row.t || row.t.length > 4096) return;
      var key = row.t.trim();
      if (!key || lowLevel.size >= DRAWN_CAP) return;
      if (row.fit && row.fit.overflow.limits > 0.5 && lowLevelOverflow.size < DRAWN_CAP) {
        var incident = {
          t: row.t, window: owner, x: row.x || 0, y: row.y || 0,
          box: row.fit.box, size: row.fit.size, floor: row.fit.floor, count: 1,
          overflow: { limits: Math.round(row.fit.overflow.limits * 100) / 100 }
        };
        lowLevelOverflow.set(JSON.stringify(incident), incident);
      }
      var previous = lowLevel.get(key);
      if (previous && (previous.route !== "offscreen" || row.route === "offscreen")) return;
      lowLevel.set(key, { t: row.t, cls: owner, window: row.route, raster: row.route !== "dom",
        route: row.route, plugin: row.plugin });
    }
    function addCanvas(canvas, owner, crop) {
      var rows = existingRaster(canvas);
      if (!rows) return;
      rows.forEach(function (row) {
        if (!crop || overlaps(row, crop)) add(row, owner);
      });
    }
    trackBitmaps(scene, visibleBitmaps, visibleWindows, add, addCanvas);
    if (domObserver) collectDom(add, addCanvas);
    var payload = {
      v: 3,
      tick: ++tick,
      ts: Date.now(),
      engine: typeof Utils !== "undefined" && Utils.RMMZ ? "MZ" : "MV",
      rendered_windows: true,
      scene: winClass(scene),
      windows: [],
      visible: [],
      drawn: [],
    };
    // The desktop title is window chrome. Keep it outside visible game rows.
    var windowTitle = typeof document !== "undefined" && document.title;
    if (typeof windowTitle === "string" && windowTitle.length <= 4096 && windowTitle.trim()) {
      payload.window_title = { t: windowTitle, route: "window-title" };
    }
    if (diagnostic) {
      payload.sites = pendingSites.splice(0, pendingSites.length).filter(function (site) {
        return visibleBitmaps.has(site.b);
      }).map(function (site) {
        return { t: site.t, window: site.b._rpgmrtOwner || "Bitmap", stack: site.stack };
      });
    }
    try {
      payload.title = $dataSystem ? $dataSystem.gameTitle : "";
    } catch (e) {}
    try {
      payload.mapId = $gameMap ? $gameMap.mapId() : null;
    } catch (e) {}
    // Diagnostics: whether this text is seen in play or out of context.
    if (typeof window !== "undefined" && typeof window.RPGMrtExploreContext === "string") {
      payload.ctx = window.RPGMrtExploreContext;
    }
    try {
      // Where the player stands, for the local diagnostics issue log.
      if ($gameMap && $gamePlayer && $gameMap.mapId()) payload.player = [$gamePlayer.x, $gamePlayer.y];
    } catch (e) {}
    try {
      payload.playtime = $gameSystem ? $gameSystem.playtime() : 0;
    } catch (e) {}

    visibleWindows.forEach(function (w) {
      try {
        var cls = winClass(w);
        var info = windowText(w);
        var rect = [
          Math.round(w.x || 0), Math.round(w.y || 0),
          Math.round(w.width || 0), Math.round(w.height || 0),
        ];
        payload.visible = payload.visible.concat(windowLines(w, cls, info)).slice(0, 128);
        payload.windows.push({
          w: cls, r: rect, text: info.text, items: info.items,
          index: info.index, open: info.open,
          message_state: cls === "Window_Message" && !!w._textState && !!w.contents._rpgmrtVisibleCount,
        });
      } catch (e) { /* An unusual window must not stop the snapshot. */ }
    });
    // Drain every bitmap that drew since the last flush, window or not. The
    // owner name recorded in trackBitmaps says what put the text up.
    for (var i = 0; i < tagged.length; i++) {
      var b = tagged[i];
      // Unconditional: a bitmap that latched the flag without being drained
      // would never report again, and that failure is invisible from outside.
      if (b) b._rpgmrtQueued = 0;
      var arr = b && b._rpgmrtDrawn;
      if (!arr || !arr.length) continue;
      if (b._rpgmrtStale) {
        b._rpgmrtSeen = Object.create(null);
        b._rpgmrtStale = false;
      }
      if (!visibleBitmaps.has(b)) {
        // Menu refreshes can paint into closed, staged, or replaced windows.
        arr.length = 0;
        continue;
      }
      var owner = b._rpgmrtOwner || "Bitmap";
      for (var j = 0; j < arr.length && payload.drawn.length < DRAWN_CAP; j++) {
        payload.drawn.push({ b: i, bitmap: b._rpgmrtObserveId, w: owner,
          t: arr[j].t, x: arr[j].x, y: arr[j].y, s: arr[j].s, route: "bitmap" });
      }
      arr.length = 0; // this tick's draws only; next tick reports changes
    }
    var message = payload.windows.some(function (w) {
      return w.message_state;
    });
    var lineDraws = payload.drawn;
    if (!message) {
      lineDraws = payload.drawn.filter(function (draw) { return draw.w !== "Window_Message"; });
      for (var k = 0; k < tagged.length; k++) {
        var bitmap = tagged[k];
        if (!bitmap || bitmap._rpgmrtOwner !== "Window_Message" || !visibleBitmaps.has(bitmap)) continue;
        var glyphs = bitmapRows(bitmap);
        glyphs.forEach(function (row) {
          if (lineDraws.length < DRAWN_CAP) {
            lineDraws.push({ b: k, bitmap: bitmap._rpgmrtObserveId, w: "Window_Message",
              t: row.t, x: row.x, y: row.y, s: row.s, route: "bitmap" });
          }
        });
      }
    }
    payload.lines = message ? assemble(payload.drawn) : assemble(lineDraws);
    payload.visible.forEach(function (row) { lowLevel.delete(row.t.trim()); });
    payload.lines.forEach(function (row) { lowLevel.delete(row.t.trim()); });
    lowLevel.forEach(function (row) { payload.visible.push(row); });
    if (typeof window !== "undefined" && window.__tfitStats && window.__tfitStats.geometry) {
      payload.overflow = [];
      lowLevelOverflow.forEach(function (row) { payload.overflow.push(row); });
      pendingOverflow.forEach(function (rows, bitmap) {
        if (!visibleBitmaps.has(bitmap)) return;
        rows.forEach(function (row) {
          if (!Object.keys(row.overflow).some(function (key) { return row.overflow[key] > 0.5; })) return;
          delete row.cellWidth;
          row.window = bitmap._rpgmrtOwner || "Bitmap";
          payload.overflow.push(row);
        });
      });
    }
    pendingOverflow.clear();
    tagged.length = 0;
    payload.src = pendingSrc.splice(0, pendingSrc.length);
    payload.scripts = pendingScripts.splice(0, pendingScripts.length);
    if (pendingComments.length) payload.comments = pendingComments.splice(0, pendingComments.length);
    payload.log = pendingLog.splice(0, pendingLog.length);
    return payload;
  }

  var DIAG_FILE = "rpgmrt-observe-diag.txt";
  var DIAG_CAP = 256 * 1024;
  var diagBytes = null;

  function makeHasher() {
    var fnv = 0x811c9dc5;
    var djb = 5381;
    function mix(code) {
      fnv = Math.imul(fnv ^ code, 0x01000193) >>> 0;
      djb = (Math.imul(djb, 33) ^ code) >>> 0;
    }
    function str(value) {
      if (value === null || value === undefined) { mix(0xfffe); return; }
      var text = typeof value === "string" ? value : String(value);
      mix(text.length);
      for (var i = 0; i < text.length; i++) mix(text.charCodeAt(i));
      mix(0xffff);
    }
    function num(value) {
      if (value === null || value === undefined) { mix(0xfffd); return; }
      if (typeof value === "number" && (value | 0) === value) {
        mix(value & 0xffff);
        mix((value >>> 16) & 0xffff);
      } else {
        str(value);
      }
    }
    function origin(w) {
      if (!w) { mix(0xfffc); return; }
      if (typeof w === "string") { str(w); return; }
      if (typeof w === "object") {
        var keys = Object.keys(w).sort();
        mix(keys.length);
        for (var i = 0; i < keys.length; i++) {
          str(keys[i]);
          str(w[keys[i]]);
        }
        return;
      }
      str(w);
    }
    function finish() {
      return (fnv >>> 0).toString(16) + ":" + (djb >>> 0).toString(16);
    }
    return { mix: mix, str: str, num: num, origin: origin, finish: finish };
  }

  function screenFingerprint(payload) {
    var h = makeHasher();
    h.str(payload.scene);
    h.num(payload.mapId);
    h.str(payload.ctx);
    h.str(payload.window_title && payload.window_title.t);
    var vis = payload.visible;
    h.num(vis.length);
    for (var i = 0; i < vis.length; i++) {
      var row = vis[i];
      h.str(row.t);
      h.str(row.cls);
      h.str(row.window);
      h.origin(row.w);
      h.str(row.route);
      h.str(row.plugin);
      h.num(row.x);
      h.num(row.y);
      h.mix(row.raster ? 1 : 0);
      h.mix(row.expanded ? 1 : 0);
    }
    var wins = payload.windows;
    h.num(wins.length);
    for (var j = 0; j < wins.length; j++) {
      var win = wins[j];
      h.str(win.w);
      var r = win.r;
      if (r) { h.num(r[0]); h.num(r[1]); h.num(r[2]); h.num(r[3]); }
      else { h.mix(0xfffb); }
      h.str(win.text);
      var items = win.items;
      if (items) {
        h.num(items.length);
        for (var k = 0; k < items.length; k++) h.str(items[k]);
      } else {
        h.mix(0xfffa);
      }
      h.num(win.index);
      h.mix(win.open ? 1 : 0);
      h.mix(win.message_state ? 1 : 0);
    }
    return h.finish();
  }

  function drawnFingerprint(payload) {
    var h = makeHasher();
    var drawn = payload.drawn;
    h.num(drawn.length);
    for (var i = 0; i < drawn.length; i++) {
      var d = drawn[i];
      h.num(d.bitmap);
      h.str(d.w);
      h.str(d.t);
      h.num(d.x);
      h.num(d.y);
      h.num(d.s);
      h.str(d.route);
    }
    var lines = payload.lines || [];
    h.num(lines.length);
    for (var j = 0; j < lines.length; j++) {
      var l = lines[j];
      h.num(l.bitmap);
      h.str(l.w);
      h.str(l.t);
      h.num(l.x);
      h.num(l.y);
      h.num(l.s);
      h.str(l.route);
    }
    return h.finish();
  }

  function flush(force) {
    if (!enabled) return;
    if (!_rpgmrtCapturing()) {
      enabled = false;
      pendingOverflow.clear();
      if (domObserver) domObserver.disconnect();
      domNodes.clear();
      disabled = true;
      if (typeof clearInterval === "function") clearInterval(timer);
      return;
    }
    var payload = null;
    var err = null;
    try {
      hookBitmap();
      payload = collect();
    } catch (e) {
      err = e;
    }
    // Diagnostics first, and outside the collection try/catch: the failure
    // this reports is precisely "flush ran but produced nothing", and a
    // diagnostic that can itself be silenced by the bug it hunts is worthless.
    if (_rpgmrtFs) {
      flush._n = (flush._n || 0) + 1;
      if (flush._n === 1 || flush._n % 40 === 0 || err) {
        try {
          var sc = sceneNow();
          var sm = typeof SceneManager === "undefined" ? "noSM" : (sc ? winClass(sc) : "noScene");
          var diagTail = flush._n + " scene=" + sm +
              " win=" + (payload ? payload.windows.length : "-") +
              " drawn=" + (payload ? payload.drawn.length : "-") +
              " src=" + (payload ? payload.src.length : "-") +
              " log=" + (payload ? payload.log.length : "-") +
              (err ? " ERR " + String(err && err.stack ? err.stack : err) : "") + "\n";
          if (diagBytes === null) {
            try { diagBytes = _rpgmrtFs.statSync(DIAG_FILE).size; }
            catch (e) { diagBytes = 0; }
          }
          var diagSize = (typeof Buffer !== "undefined" && Buffer.byteLength
            ? Buffer.byteLength(diagTail, "utf8") : diagTail.length) + 11;
          // Periodic heartbeats stop at 256 KiB; errors are always recorded.
          if (err || diagBytes + diagSize <= DIAG_CAP) {
            _rpgmrtFs.appendFileSync(
            "rpgmrt-observe-diag.txt",
            "[v1] flush#" + diagTail
            );
            diagBytes += diagSize;
          }
        } catch (e) {}
      }
    }
    if (err) {
      disabled = true;
      lastError = String(err);
      _rpgmrtFail("flush", err);
      return;
    }
    if (!payload) return;
    // A source string is always worth sending, even on an empty screen: it was
    // captured where it was produced, and the text may have flashed by and
    // vanished long before this payload is built. Dropping it because nothing
    // is on screen now is exactly how a transitory line goes unrecorded.
    var captured = payload.src.length > 0 || payload.scripts.length > 0 || payload.log.length > 0 ||
      (payload.overflow && payload.overflow.length > 0) || !!payload.comments ||
      (payload.sites && payload.sites.length > 0);
    // Send on change; a quiet screen still beats every ~10 s as liveness.
    var screen = screenFingerprint(payload);
    var hasDrawn = payload.drawn.length > 0 || (payload.lines && payload.lines.length > 0);
    var drawn = hasDrawn ? drawnFingerprint(payload) : null;
    var screenChanged = screen !== flush.screen;
    var drawnChanged = hasDrawn && drawn !== flush.drawn;
    var beat = payload.tick % 40 === 0;
    if (force || captured || screenChanged || drawnChanged || beat) {
      flush.screen = screen;
      if (hasDrawn) flush.drawn = drawn;
      else if (screenChanged) flush.drawn = null;
      try {
        send(payload);
      } catch (e) {
        disabled = true;
        lastError = String(e);
        _rpgmrtFail("send", e);
      }
    }
  }

  // ------------------------------------------------------ instant events --
  // Polling is 250 ms; dialogue must not wait for the next poll.
  function instant(fn) {
    return function () {
      var result = fn.apply(this, arguments);
      try {
        if (enabled) setTimeout(function () {
          flush(true);
        }, 0);
      } catch (e) {
        _rpgmrtFail("instant", e);
      }
      return result;
    };
  }

  function hookInstant() {
    if (!enabled) return;
    try {
      if (typeof Window_Message !== "undefined" && Window_Message.prototype.startMessage) {
        Window_Message.prototype.startMessage = instant(Window_Message.prototype.startMessage);
      }
      if (typeof Window_ChoiceList !== "undefined" && Window_ChoiceList.prototype.start) {
        Window_ChoiceList.prototype.start = instant(Window_ChoiceList.prototype.start);
      }
      if (typeof Game_Map !== "undefined" && Game_Map.prototype.setup) {
        Game_Map.prototype.setup = instant(Game_Map.prototype.setup);
      }
    } catch (e) {
      lastError = String(e);
    }
    // Install the text hooks before the first event can run, even if no
    // screen has been flushed yet.
    try {
      hookBitmap();
      hookInterpreter();
      hookBattleLog();
    } catch (e) {
      lastError = String(e);
    }
  }

  if (_rpgmrtFs) {
    try {
      _rpgmrtFs.appendFileSync(
        "rpgmrt-observe-boot.txt",
        "[v1] ready enabled=" + enabled + " fs=" + !!FS + " interval=" + INTERVAL +
          " http=" + HTTP_ON + " paramFile=" + String(params.file) + "\n"
      );
    } catch (e) {}
  }
  if (enabled) {
    try { hookBitmap(); } catch (e) { _rpgmrtFail("bitmap", e); }
    try { hookLowLevel(); } catch (e) { _rpgmrtFail("low-level", e); }
    if (typeof setInterval !== "undefined") {
      timer = setInterval(function () {
        flush(false);
      }, INTERVAL);
    }
    setTimeout(hookInstant, 0);
  }

  return {
    flush: flush,
    overflowActive: function () { return enabled; },
    recordOverflow: recordOverflow,
    recordCompanion: recordCompanion,
    drawWrappedLabel: drawWrappedLabel,
    state: function () {
      return { disabled: disabled, fails: failCount, lastError: lastError, tick: tick };
    },
  };
} catch (e) {
  _rpgmrtFail("init", e);
  return null;
}
})();
