//=============================================================================
// RPGMrtLoadTime.js
//=============================================================================
/*:
 * @target MZ
 * @plugindesc RPGMrt load-time translation: applies the translation file as data loads.
 * @author RPGMrt
 *
 * @param file
 * @text Translation file
 * @desc Absolute path of the translation file (set by RPGMrt).
 *
 * @param name
 * @text File name
 * @desc The translation file's name, looked up in the working copy when the path cannot be read.
 *
 * @param ranges
 * @text Source script ranges
 * @desc JSON list of [first, last] code points of the source language's own scripts.
 *
 * @param mode
 * @text Mode
 * @desc load_time applies translations as data loads; draw_time changes nothing in memory and translates text as it is drawn.
 *
 * @help
 * Installed and configured by RPGMrt. The game's files stay as they are:
 * this plugin applies the translation file's operations to each data file,
 * plugin text file and plugin parameter as it is loaded, and swaps labels
 * (terms, database names, map names, short plugin strings) when they are
 * drawn, so the game's own logic keeps seeing the original labels.
 * The same script is installed twice: as RPGMrtLoadTimeEarly first in the
 * list (parameters and file hooks) and as RPGMrtLoadTime after text fit
 * (data and draw hooks). In draw_time mode nothing the game holds is
 * changed: every translation is applied where text reaches the screen.
 * See docs/translation-file.md in RPGMrt.
 */
var RPGMrtLoadTime = (function () {
    "use strict";

    var PLUGIN_NAME = "RPGMrtLoadTime";
    var EARLY_NAME = "RPGMrtLoadTimeEarly";
    var FORMAT_VERSION = 1;
    // Also enforced by the Rust translation file reader and writer.
    var TRANSLATION_LIMIT = 256 * 1024 * 1024;
    var LOG_FILE = "rpgmrt-loadtime.jsonl";
    // Matches rpgmrt-events.jsonl: stop appending diagnostic rows past 1 MiB.
    var LOG_CAP = 1024 * 1024;
    var scope = typeof window !== "undefined" ? window : globalThis;

    // The later entry of the same script: the early one already read the
    // translation file and adds its data and draw hooks now.
    var previous = scope.RPGMrtLoadTime;
    if (previous && previous.started && !scope.__rpgmrtLoadTimeTest) {
        if (typeof previous.late === "function") {
            try { previous.late(); }
            catch (e) { console.warn(PLUGIN_NAME + ": draw hooks disabled (" + (e && e.message) + ")"); }
        }
        return previous;
    }

    function now() {
        return (typeof performance !== "undefined" && performance.now) ? performance.now() : Date.now();
    }

    // ---- The `was` hash (src/engine/mvmz/loadtime.rs: was_hash) ----

    function canonical(value, drawOnly) {
        if (value === null || value === undefined) { return "null"; }
        if (typeof value === "boolean") { return value ? "true" : "false"; }
        if (typeof value === "number") { return value === 0 ? "0" : String(value); }
        if (typeof value === "string") { return "\"" + value.replace(/["\\]/g, "\\$&") + "\""; }
        if (Array.isArray(value)) {
            var list = drawOnly ? value : listOfData(value);
            return "[" + list.map(function (item) { return canonical(item, drawOnly); }).join(",") + "]";
        }
        var keys = Object.keys(value).sort();
        return "{" + keys.map(function (key) {
            var item = drawOnly ? value[key] : dataProperty(value, key).value;
            return canonical(key) + ":" + canonical(item, drawOnly);
        }).join(",") + "}";
    }

    function hex(n) { return ("0000000" + (n >>> 0).toString(16)).slice(-8); }

    function wasHash(value, drawOnly) {
        var text = canonical(value, drawOnly);
        var fnv = 0x811c9dc5, djb = 5381;
        for (var i = 0; i < text.length; i++) {
            var unit = text.charCodeAt(i);
            fnv = Math.imul(fnv ^ unit, 0x01000193) >>> 0;
            djb = (Math.imul(djb, 33) ^ unit) >>> 0;
        }
        return hex(fnv) + hex(djb);
    }

    // ---- Operations ----

    function parsePointer(text) {
        if (text === "") { return []; }
        if (typeof text !== "string" || text.charAt(0) !== "/") { return null; }
        return text.slice(1).split("/").map(function (part) {
            return part.replace(/~1/g, "/").replace(/~0/g, "~");
        });
    }

    var MISSING = {}, ACCESSOR = {}, READONLY = {};

    function dataProperty(object, key) {
        var descriptor = Object.getOwnPropertyDescriptor(object, key);
        if (!descriptor) { throw MISSING; }
        if (!Object.prototype.hasOwnProperty.call(descriptor, "value")) { throw ACCESSOR; }
        return descriptor;
    }

    function listOfData(array) {
        var length = dataProperty(array, "length").value;
        var list = new Array(length);
        for (var i = 0; i < length; i++) {
            var descriptor = Object.getOwnPropertyDescriptor(array, i);
            if (descriptor) {
                if (!Object.prototype.hasOwnProperty.call(descriptor, "value")) { throw ACCESSOR; }
                list[i] = descriptor.value;
            } else if (i in array) { throw ACCESSOR; }
        }
        return list;
    }

    function requireWritable(object, descriptor) {
        if (!object || !descriptor.writable || Object.isFrozen(object)) { throw READONLY; }
    }

    function resolve(root, path) {
        var parent = null, key = null, descriptor = null, current = root;
        for (var i = 0; i < path.length; i++) {
            if (current === null || typeof current !== "object") { throw MISSING; }
            key = path[i];
            if (Array.isArray(current) && !/^(0|[1-9][0-9]*)$/.test(key)) { throw MISSING; }
            parent = current;
            descriptor = dataProperty(parent, key);
            current = descriptor.value;
        }
        return { parent: parent, key: key, descriptor: descriptor, value: current };
    }

    // A JSON value detached from live objects, without using their getters,
    // array methods, or toJSON.
    function copyOf(value) {
        if (value === null || typeof value !== "object") { return value; }
        if (Array.isArray(value)) { return listOfData(value).map(copyOf); }
        var out = {};
        Object.keys(value).forEach(function (key) {
            Object.defineProperty(out, key, { value: copyOf(dataProperty(value, key).value),
                                              writable: true, enumerable: true, configurable: true });
        });
        return out;
    }

    function skipReason(error) {
        if (error === MISSING) { return "missing"; }
        if (error === ACCESSOR) { return "accessor"; }
        if (error === READONLY) { return "readonly"; }
        return "exception";
    }

    // Preserve array identity at initial load and for root arrays. Validate
    // every affected index before changing any of them.
    function commitSplice(array, next, start) {
        var length = dataProperty(array, "length");
        if (length.value !== next.length) { requireWritable(array, length); }
        var changes = [];
        for (var i = start; i < Math.max(length.value, next.length); i++) {
            var before = Object.getOwnPropertyDescriptor(array, i);
            var after = Object.getOwnPropertyDescriptor(next, i);
            if (before && after && Object.is(before.value, after.value)) { continue; }
            if (before && !before.writable ||
                before && !after && !before.configurable ||
                !before && after && !Object.isExtensible(array)) { throw READONLY; }
            if (before || after) { changes.push({ index: i, before: before, after: after }); }
        }
        changes.forEach(function (change) {
            if (!change.after) { delete array[change.index]; }
            else if (change.before) { array[change.index] = change.after.value; }
            else Object.defineProperty(array, change.index, change.after);
        });
        if (length.value !== next.length) { array.length = next.length; }
    }

    /**
     * Apply one operation or take it back. Live nested splices replace the
     * list so a running event keeps the list it started with.
     */
    function editOne(root, op, undo, record, initial) {
        try {
            var path = parsePointer(op.at);
            if (!path) { return "missing"; }
            var found = resolve(root, path);
            var value = found.value, answer, previous, inPlace = false;
            if (op.op === "set") {
                requireWritable(found.parent, found.descriptor);
                if (!Object.prototype.hasOwnProperty.call(op, "to")) { return "invalid"; }
                if (wasHash(value) !== (record ? wasHash(op.to) : op.was)) { return "hash"; }
                answer = copyOf(record ? record.value : op.to);
                if (undo) { previous = { op: op, value: copyOf(value) }; }
            } else if (op.op === "splice" && Array.isArray(value)) {
                if (!Array.isArray(op.insert)) { return "invalid"; }
                if (Object.isFrozen(value)) { return "readonly"; }
                inPlace = initial || !found.parent;
                if (!inPlace) { requireWritable(found.parent, found.descriptor); }
                answer = listOfData(value);
                var remove = record ? op.insert.length : op.remove;
                if (!Number.isInteger(op.index) || op.index < 0 || !Number.isInteger(remove) ||
                    remove < 0 || op.index + remove > answer.length) { return "invalid"; }
                if (wasHash(answer) !== (record ? record.hash : op.was)) { return "hash"; }
                var insert = copyOf(record ? record.removed : op.insert);
                var removed = Array.prototype.splice.apply(answer, [op.index, remove].concat(insert));
                if (record && wasHash(answer) !== op.was) { return "hash"; }
                if (undo) { previous = { op: op, removed: copyOf(removed), hash: wasHash(answer) }; }
            } else {
                return "invalid";
            }
            if (inPlace) { commitSplice(value, answer, op.index); }
            else { found.parent[found.key] = answer; }
            if (undo) { undo.push(previous); }
            return null;
        } catch (error) {
            return skipReason(error);
        }
    }

    /** Apply a file, reporting each skipped operation independently. */
    function applyOps(root, ops, onSkip, undo) {
        var applied = 0, skipped = 0;
        for (var i = 0; i < ops.length; i++) {
            var why = editOne(root, ops[i], undo, null, true);
            if (why === null) { applied++; }
            else {
                skipped++;
                if (onSkip) { try { onSkip(ops[i], why); } catch (e) { /* Diagnostics only. */ } }
            }
        }
        return { applied: applied, skipped: skipped };
    }

    // ---- Labels at draw time ----

    function inRanges(ranges, code) {
        var lo = 0, hi = ranges.length - 1;
        while (lo <= hi) {
            var mid = (lo + hi) >> 1;
            if (code < ranges[mid][0]) { hi = mid - 1; }
            else if (code > ranges[mid][1]) { lo = mid + 1; }
            else { return true; }
        }
        return false;
    }

    function codeAt(text, index) {
        var code = text.charCodeAt(index);
        if (code >= 0xd800 && code <= 0xdbff && index + 1 < text.length) {
            var low = text.charCodeAt(index + 1);
            if (low >= 0xdc00 && low <= 0xdfff) { return (code - 0xd800) * 0x400 + (low - 0xdc00) + 0x10000; }
        }
        return code;
    }

    function codeBefore(text, index) {
        var code = text.charCodeAt(index - 1);
        if (code >= 0xdc00 && code <= 0xdfff && index >= 2) {
            var high = text.charCodeAt(index - 2);
            if (high >= 0xd800 && high <= 0xdbff) { return (high - 0xd800) * 0x400 + (code - 0xdc00) + 0x10000; }
        }
        return code;
    }

    function isWordCode(code) {
        if (code >= 48 && code <= 57) { return true; }
        var ch = String.fromCharCode(code);
        return code > 0xffff || ch.toLowerCase() !== ch.toUpperCase();
    }

    /**
     * A swapper for drawn text. A label is replaced where it is a whole
     * source-language span: the characters beside it are not in the source
     * scripts, or start another label. A label with no source-script
     * characters (or a pair without distinct scripts) needs word boundaries.
     * Longest labels are tried first. Anything else is left as drawn.
     */
    function makeSwapper(labels, ranges) {
        var byFirst = Object.create(null);
        var count = 0;
        Object.keys(labels).forEach(function (key) {
            var to = labels[key];
            if (!key || typeof to !== "string" || to === key) { return; }
            (byFirst[key.charAt(0)] = byFirst[key.charAt(0)] || []).push(key);
            count++;
        });
        Object.keys(byFirst).forEach(function (first) {
            byFirst[first].sort(function (a, b) { return b.length - a.length; });
        });
        var sourceKey = Object.create(null);
        function hasSource(key) {
            if (sourceKey[key] === undefined) {
                var found = false;
                for (var i = 0; i < key.length && !found; i++) { found = inRanges(ranges, codeAt(key, i)); }
                sourceKey[key] = found;
            }
            return sourceKey[key];
        }
        function matchAt(text, index) {
            var keys = byFirst[text.charAt(index)];
            if (!keys) { return null; }
            for (var i = 0; i < keys.length; i++) {
                if (text.substr(index, keys[i].length) === keys[i]) { return keys[i]; }
            }
            return null;
        }
        function edgeOk(text, index, key, before, previousEnd) {
            if (before ? index === 0 : index >= text.length) { return true; }
            if (before && previousEnd === index) { return true; }
            var code = before ? codeBefore(text, index) : codeAt(text, index);
            if (!before && matchAt(text, index)) { return true; }
            return (ranges.length && hasSource(key)) ? !inRanges(ranges, code) : !isWordCode(code);
        }
        var cache = new Map();
        function swap(text) {
            if (typeof text !== "string" || !text || !count) { return text; }
            if (Object.prototype.hasOwnProperty.call(labels, text) && typeof labels[text] === "string") {
                return labels[text];
            }
            var hit = cache.get(text);
            if (hit !== undefined) { return hit; }
            var out = "", index = 0, previousEnd = -1, changed = false;
            while (index < text.length) {
                var key = matchAt(text, index);
                if (key && edgeOk(text, index, key, true, previousEnd) &&
                    edgeOk(text, index + key.length, key, false)) {
                    out += labels[key];
                    index += key.length;
                    previousEnd = index;
                    changed = true;
                } else {
                    out += text.charAt(index);
                    index++;
                }
            }
            var result = changed ? out : text;
            if (cache.size > 4096) { cache.clear(); }
            cache.set(text, result);
            return result;
        }
        return swap;
    }

    // ---- The translation file and the local log ----

    function nodeFs() {
        try {
            if (typeof require === "function" && typeof process !== "undefined") { return require("fs"); }
        } catch (e) { /* Not NW.js. */ }
        return null;
    }

    function copyRoot(fs) {
        try {
            var path = require("path");
            var root = process.cwd();
            while (!fs.existsSync(path.join(root, ".rpgmrt-source"))) {
                var parent = path.dirname(root);
                if (parent === root) { return null; }
                root = parent;
            }
            return root;
        } catch (e) { return null; }
    }

    function makeLog(fs, root) {
        var file = (fs && root) ? require("path").join(root, LOG_FILE) : null;
        var written = null;
        return function (row) {
            row.v = 1;
            try {
                if (file) {
                    var line = JSON.stringify(row) + "\n";
                    var size = (typeof Buffer !== "undefined" && Buffer.byteLength)
                        ? Buffer.byteLength(line, "utf8") : line.length;
                    if (written === null) {
                        try { written = fs.statSync(file).size; } catch (e) { written = 0; }
                    }
                    if (written + size > LOG_CAP) { return; }
                    fs.appendFileSync(file, line);
                    written += size;
                } else if (row.kind !== "timing") {
                    console.warn(PLUGIN_NAME + ": " + JSON.stringify(row));
                }
            } catch (e) { /* A log must not interrupt the game. */ }
        };
    }

    function candidates(file, name, root) {
        var list = [];
        if (file) {
            list.push(file);
            // Proton runs NW.js with the Linux root as drive Z:.
            if (file.charAt(0) === "/") { list.push("Z:" + file.replace(/\//g, "\\")); }
        }
        if (name && root) { list.push(require("path").join(root, name)); }
        return list;
    }

    function parseTranslation(raw) {
        var parsed;
        try { parsed = JSON.parse(raw.charCodeAt(0) === 0xfeff ? raw.slice(1) : raw); }
        catch (e) { throw new Error("invalid translation file JSON"); }
        if (!parsed || parsed.v !== FORMAT_VERSION || typeof parsed.files !== "object") {
            throw new Error("unsupported translation file version");
        }
        return parsed;
    }

    function readTranslationText(fs, file) {
        var fd = fs.openSync(file, "r");
        function tooLarge() {
            var error = new Error("The translation file is larger than the 256 MiB limit.");
            error.code = "RPGT_TRANSLATION_SIZE";
            return error;
        }
        try {
            var size = fs.fstatSync(fd).size;
            if (size > TRANSLATION_LIMIT) { throw tooLarge(); }
            var BufferType = require("buffer").Buffer;
            // Old MV builds ship an NW.js version without Buffer.alloc.
            function buffer(length) {
                return BufferType.alloc ? BufferType.alloc(length) : new BufferType(length);
            }
            var bytes = buffer(size);
            var used = 0;
            while (used < size) {
                var count = fs.readSync(fd, bytes, used, size - used, null);
                if (!count) { break; }
                used += count;
            }
            if (used !== size || fs.readSync(fd, buffer(1), 0, 1, null)) {
                if (size === TRANSLATION_LIMIT && used === size) { throw tooLarge(); }
                var changed = new Error("The translation file changed while it was being read.");
                changed.code = "RPGT_TRANSLATION_SIZE";
                throw changed;
            }
            return bytes.toString("utf8");
        } finally {
            fs.closeSync(fd);
        }
    }

    function readTranslation(fs, list, log) {
        for (var i = 0; i < list.length; i++) {
            var raw;
            try { raw = readTranslationText(fs, list[i]); }
            catch (e) {
                if (e.code !== "RPGT_TRANSLATION_SIZE") { continue; }
                log({ kind: "error", message: String(e.message) });
                return null;
            }
            try {
                var parsed = parseTranslation(raw);
                parsed.__path = list[i];
                return parsed;
            } catch (e) {
                log({ kind: "error", message: String(e && e.message) });
                return null;
            }
        }
        log({ kind: "error", message: "translation file not found" });
        return null;
    }

    // ---- Live answers ----

    // Diagnostics identify a repeated exception without recording its text.
    function errorReporter(log) {
        var seen = new Set();
        return function (where, error) {
            try {
                var message = typeof error === "string" ? error : "";
                if (error && typeof error === "object") {
                    var descriptor = Object.getOwnPropertyDescriptor(error, "message");
                    if (descriptor && typeof descriptor.value === "string") { message = descriptor.value; }
                }
                if (seen.has(message)) { return; }
                seen.add(message);
                log({ kind: "error", message: where, error_id: wasHash(message) });
            } catch (e) { /* Reporting must not interrupt the game. */ }
        };
    }

    /**
     * Watch the translation file. RPGMrt rewrites it whole (a temporary file
     * renamed over it) when an answer arrives, so a changed size or time
     * means a complete new version: it is read, applied to the data already
     * loaded, and the windows on screen are redrawn. No reload is needed.
     */
    function watch(global, fs, file, installed, translation, log, every) {
        var given = new Set();
        var report = installed.reportError || errorReporter(log);
        var stamp = null;
        var current = translation, pending = true, redraw = false, forceRedraw = false;
        // MV's older NW.js has no mtimeMs; a rename also changes the inode.
        function stampOf(info) { return info.size + ":" + (info.mtime ? +info.mtime : 0) + ":" + info.ino; }
        try { stamp = stampOf(fs.statSync(file)); } catch (e) { stamp = null; }
        function deliver() {
            if (!pending) { return; }
            try {
                var hooks = global.__rpgmrtLiveRows;
                if (!hooks) { return; }
                var rows = current.live && current.live.drawn;
                var keys = new Set();
                var fresh = Array.isArray(rows) ? rows.filter(function (row) {
                    var key = JSON.stringify(row);
                    if (given.has(key) || keys.has(key)) { return false; }
                    keys.add(key);
                    return true;
                }) : [];
                if (fresh.length) {
                    hooks.apply(fresh);
                    keys.forEach(function (key) { given.add(key); });
                    redraw = true;
                }
                if (redraw || forceRedraw) {
                    hooks.redraw(forceRedraw);
                    redraw = false;
                    forceRedraw = false;
                }
                pending = false;
            } catch (e) { report("live delivery", e); }
        }
        deliver();
        function poll() {
            try {
                var info;
                try { info = fs.statSync(file); }
                catch (e) { if (e.code === "ENOENT") { return false; } throw e; }
                var nextStamp = stampOf(info);
                if (nextStamp === stamp) { deliver(); return false; }
                stamp = nextStamp;
                var next;
                try { next = parseTranslation(readTranslationText(fs, file)); }
                catch (e) {
                    report(e.code === "RPGT_TRANSLATION_SIZE" ? e.message : "live file read or parse", e);
                    return false;
                }
                var changed = installed.update(next);
                current = next;
                pending = true;
                forceRedraw = forceRedraw || changed.ops > 0 || changed.labels > 0;
                deliver();
                log({ kind: "live", ops: changed.ops, labels: changed.labels, skipped: changed.skipped });
                return true;
            } catch (e) { report("live poll", e); return false; }
        }
        if (every && typeof setInterval === "function") { setInterval(poll, every); }
        return poll;
    }

    // ---- Plugin parameters ----

    var FAIL = {};

    /**
     * Set the value at `path` if it still hashes to `op.was`. A string met
     * with segments left holds JSON (the editor's structs and lists): it is
     * parsed, changed and serialised again. Nothing changes on a failure.
     */
    function setDeep(value, path, index, op) {
        if (index === path.length) {
            return wasHash(value) === op.was ? copyOf(op.to) : FAIL;
        }
        if (typeof value === "string") {
            var decoded;
            try { decoded = JSON.parse(value); } catch (e) { return FAIL; }
            if (decoded === null || typeof decoded !== "object") { return FAIL; }
            var inner = setDeep(decoded, path, index, op);
            return inner === FAIL ? FAIL : JSON.stringify(inner);
        }
        if (value === null || typeof value !== "object") { return FAIL; }
        var key = path[index];
        if (Array.isArray(value) && !/^(0|[1-9][0-9]*)$/.test(key)) { return FAIL; }
        var descriptor = dataProperty(value, key);
        var result = setDeep(descriptor.value, path, index + 1, op);
        if (result === FAIL) { return FAIL; }
        // Objects are edited at their leaf. A containing JSON string does
        // need replacing, but a containing object keeps its identity.
        if (descriptor.value !== result) {
            requireWritable(value, descriptor);
            value[key] = result;
        }
        return value;
    }

    /** Rewrite the parameters PluginManager stores, by plugin name (MV and MZ). */
    function applyParameters(manager, ops, onSkip) {
        var applied = 0, skipped = 0;
        for (var i = 0; i < ops.length; i++) {
            var op = ops[i], why = "invalid";
            try {
                if (manager && op.op === "param" && typeof op.plugin === "string") {
                    var store = manager._parameters;
                    var params = store && store[op.plugin.toLowerCase()];
                    var path = parsePointer(op.at);
                    if (path && path.length && params && typeof params === "object") {
                        why = setDeep(params, path, 0, op) === FAIL ? "hash" : null;
                    }
                }
            } catch (e) { why = skipReason(e); }
            if (why === null) { applied++; }
            else {
                skipped++;
                if (onSkip) { try { onSkip(op, why); } catch (e) { /* Diagnostics only. */ } }
            }
        }
        return { applied: applied, skipped: skipped };
    }

    // ---- Plugin text files ----

    /** `cell` operations on a file's text; a leading byte-order mark is kept. */
    function applyTextOps(text, ops, onSkip) {
        var bom = text.charCodeAt(0) === 0xfeff ? "﻿" : "";
        var body = bom ? text.slice(1) : text;
        var sorted = ops.slice().sort(function (a, b) { return b.start - a.start; });
        var applied = 0, skipped = 0, limit = body.length;
        for (var i = 0; i < sorted.length; i++) {
            var op = sorted[i];
            if (op.op === "cell" && op.start >= 0 && op.start <= op.end && op.end <= limit &&
                wasHash(body.slice(op.start, op.end)) === op.was) {
                body = body.slice(0, op.start) + op.to + body.slice(op.end);
                limit = op.start;
                applied++;
            } else {
                skipped++;
                if (onSkip) { onSkip(op); }
            }
        }
        return { text: bom + body, applied: applied, skipped: skipped };
    }

    function decodeBytes(bytes, charset) {
        try {
            if (typeof TextDecoder === "function") { return new TextDecoder(charset || "utf-8").decode(bytes); }
            if (typeof Buffer !== "undefined" && (!charset || charset === "utf-8")) {
                return Buffer.from(bytes).toString("utf8");
            }
        } catch (e) { /* An unknown charset: the operation is skipped. */ }
        return null;
    }

    function encodeUtf8(text) {
        if (typeof TextEncoder === "function") { return new TextEncoder().encode(text); }
        return new Uint8Array(Buffer.from(text, "utf8"));
    }

    function fromHex(hex) {
        var out = new Uint8Array(hex.length >> 1);
        for (var i = 0; i < out.length; i++) { out[i] = parseInt(hex.substr(i * 2, 2), 16); }
        return out;
    }

    /** `cell` operations on a file's bytes, for loaders that decode it themselves. */
    function applyByteOps(bytes, ops, onSkip) {
        var sorted = ops.slice().sort(function (a, b) { return b.bstart - a.bstart; });
        var parts = [], end = bytes.length, applied = 0, skipped = 0;
        for (var i = 0; i < sorted.length; i++) {
            var op = sorted[i];
            var fits = op.op === "cell" && op.bstart >= 0 && op.bstart <= op.bend && op.bend <= end;
            var original = fits ? decodeBytes(bytes.subarray(op.bstart, op.bend), op.charset) : null;
            if (original !== null && wasHash(original) === op.was) {
                parts.unshift(bytes.subarray(op.bend, end));
                parts.unshift(op.raw ? fromHex(op.raw) : encodeUtf8(op.to));
                end = op.bstart;
                applied++;
            } else {
                skipped++;
                if (onSkip) { onSkip(op); }
            }
        }
        if (!applied) { return { bytes: bytes, applied: 0, skipped: skipped }; }
        parts.unshift(bytes.subarray(0, end));
        var length = 0;
        parts.forEach(function (part) { length += part.length; });
        var out = new Uint8Array(length), at = 0;
        parts.forEach(function (part) { out.set(part, at); at += part.length; });
        return { bytes: out, applied: applied, skipped: skipped };
    }

    function isBytes(value) {
        return value !== null && typeof value === "object" && typeof value.length === "number" &&
            typeof value.subarray === "function";
    }

    // ---- The shared state: operations, labels and the file patchers ----

    function labelTextOf(translation) {
        var out = Object.create(null);
        [translation.labels || {}, (translation.live && translation.live.labels) || {}].forEach(function (labels) {
            Object.keys(labels).forEach(function (key) {
                if (labels[key] && typeof labels[key].to === "string" && labels[key].to !== key) {
                    out[key] = labels[key].to;
                }
            });
        });
        return out;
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

    // ---- The display context ----
    //
    // Above zero while RPGMrt's wrappers around the engine's display paths
    // run: text being prepared, measured or drawn for the screen. Hooks that
    // return a value to their caller (a converter, a message getter) swap
    // text only inside it, so the game's own code, a plugin at boot or an
    // event script reading the same value gets what the engine returns.
    // Shared with text fit and the observer through the global object.

    function displayContext(global) {
        var context = global.__rpgmrtDisplayContext;
        if (context && typeof context.depth === "number") {
            if (typeof context.convert !== "number") { context.convert = 0; }
            return context;
        }
        context = { depth: 0, convert: 0 };
        try {
            Object.defineProperty(global, "__rpgmrtDisplayContext",
                                  { value: context, configurable: true, writable: true });
        } catch (e) { global.__rpgmrtDisplayContext = context; }
        return context;
    }

    // `converts`: the engine's own text paths (a text state, a measure, a
    // message window) also take translated conversions (`context.convert`).
    // Any other drawing code is only in the display context, with no
    // translated conversions, also when a message window started it (an item
    // list for an item choice): a game plugin there that converts text and
    // keeps the result (writes it back into a data object) gets the engine's
    // result, as without RPGMrt.
    function inContext(context, method, converts) {
        var wrapped = converts ? function () {
            context.depth++;
            context.convert++;
            try { return method.apply(this, arguments); }
            finally { context.depth--; context.convert--; }
        } : function () {
            // Another window's drawing, even one a message window started,
            // is not a text path of its own.
            var converting = context.convert;
            context.depth++;
            context.convert = 0;
            try { return method.apply(this, arguments); }
            finally { context.depth--; context.convert = converting; }
        };
        wrapped.__rpgmrtDisplay = true;
        return wrapped;
    }

    // Window methods that prepare, measure or draw text for the screen.
    var DISPLAY_METHODS = ["drawTextEx", "createTextState", "processAllText", "textSizeEx", "textWidthEx",
                           "drawText"];
    // Windows whose every method is a display path: messages, choices, the
    // name box and scrolling text.
    var DISPLAY_WINDOWS = ["Window_Message", "Window_ChoiceList", "Window_NameBox", "Window_ScrollText"];
    // Other windows' display entry points.
    var DISPLAY_ENTRIES = { Window_Help: ["setText", "setItem", "refresh"],
                            Window_BattleLog: ["addText", "drawLineText", "refresh"] };

    /** Wrap the engine's display paths, and plugins' overrides of them, in the display context. */
    function installDisplayContext(global, state) {
        var context = state.context;
        function wrap(proto, key, converts) {
            var descriptor = Object.getOwnPropertyDescriptor(proto, key);
            if (!descriptor || typeof descriptor.value !== "function" || !descriptor.writable ||
                descriptor.value.__rpgmrtDisplay) { return; }
            var method = descriptor.value;
            if (key === "createTextState" && state.messageText) {
                method = function (text) {
                    try { arguments[0] = state.messageText(this, text); }
                    catch (e) { state.reportError("message label swap", e); }
                    return descriptor.value.apply(this, arguments);
                };
            }
            proto[key] = inContext(context, method, converts);
        }
        var Window_Base = global.Window_Base;
        if (!Window_Base || !Window_Base.prototype) { return; }
        Object.getOwnPropertyNames(global).forEach(function (name) {
            if (!/^Window_/.test(name)) { return; }
            var ctor;
            try { ctor = global[name]; } catch (e) { return; }
            if (typeof ctor !== "function" || !ctor.prototype ||
                (ctor !== Window_Base && !(ctor.prototype instanceof Window_Base))) { return; }
            var proto = ctor.prototype;
            DISPLAY_METHODS.forEach(function (key) { wrap(proto, key, key !== "drawText"); });
            var windowLike = DISPLAY_WINDOWS.some(function (base) {
                var baseCtor = global[base];
                return typeof baseCtor === "function" &&
                    (ctor === baseCtor || ctor.prototype instanceof baseCtor);
            });
            if (windowLike) {
                Object.getOwnPropertyNames(proto).forEach(function (key) {
                    if (key !== "constructor") { wrap(proto, key, true); }
                });
            }
            // A window's own drawing: `refresh` and its `draw...` methods.
            Object.getOwnPropertyNames(proto).forEach(function (key) {
                if (key === "refresh" || /^draw[A-Z]/.test(key)) { wrap(proto, key); }
            });
            (DISPLAY_ENTRIES[name] || []).forEach(function (key) { wrap(proto, key); });
        });
    }

    function prepare(global, translation, ranges, log) {
        var files = translation.files || {};
        var live = translation.live || {};
        var lowerKeys = Object.create(null);
        var profile = { on: false, ms: 0, calls: 0 };
        var state = {
            log: log, profile: profile,
            labelText: labelTextOf(translation),
            stats: { files: 0, ops: 0, skipped: 0, ms: 0 },
            inDataManager: 0, drawing: 0, context: displayContext(global)
        };
        var swapper = makeSwapper(state.labelText, ranges || []);
        state.reportError = errorReporter(log);
        state.labelSwap = function (text) {
            try { return swapper(text); }
            catch (e) { state.reportError("label swap", e); return text; }
        };
        state.swap = state.labelSwap;
        // The data objects the game holds, with what each applied operation
        // replaced, so a newer translation file can be applied to them.
        var loaded = Object.create(null);

        function index() {
            lowerKeys = Object.create(null);
            [files, live.files || {}].forEach(function (set) {
                Object.keys(set).forEach(function (key) {
                    if (/^data\//.test(key)) { lowerKeys[key.toLowerCase()] = key; }
                });
            });
        }
        index();

        // The live section's operations for a file stand in for the file's own.
        function opsFor(key) {
            var liveFiles = live.files || {};
            return Object.prototype.hasOwnProperty.call(liveFiles, key) ? liveFiles[key] : files[key];
        }
        state.opsFor = opsFor;
        /** Every file with operations, the live section's included. */
        state.fileKeys = function () {
            var keys = Object.keys(files);
            Object.keys(live.files || {}).forEach(function (key) {
                if (keys.indexOf(key) < 0) { keys.push(key); }
            });
            return keys;
        };

        function timing(key, started, total, result) {
            var ms = now() - started;
            state.stats.files++; state.stats.ops += result.applied;
            state.stats.skipped += result.skipped; state.stats.ms += ms;
            log({ kind: "timing", file: key, ms: Math.round(ms * 1000) / 1000,
                  ops: total, applied: result.applied, skipped: result.skipped });
        }

        function skipper(key) {
            return function (op, why) {
                var at = op.op === "cell" ? "/" + op.row + "/" + op.col : op.at;
                log({ kind: "mismatch", file: key, at: at, op: op.op, why: why || "hash" });
            };
        }

        /** Apply a data file's operations to its parsed object; `keep` tracks it for live answers. */
        state.patch = function (key, object, keep) {
            var ops = opsFor(key);
            if (keep && object !== null && typeof object === "object") {
                // One map is held at a time.
                if (/^data\/Map\d+\.json$/i.test(key)) {
                    Object.keys(loaded).forEach(function (name) {
                        if (/^data\/Map\d+\.json$/i.test(name)) { delete loaded[name]; }
                    });
                }
                loaded[key] = { root: object, applied: [], skipped: new Set() };
            }
            if (!ops || !ops.length || object === null || typeof object !== "object") { return object; }
            var started = now();
            var entry = keep ? loaded[key] : null;
            var skip = skipper(key);
            timing(key, started, ops.length, applyOps(object, ops, function (op, why) {
                if (entry) { entry.skipped.add(JSON.stringify(op)); }
                skip(op, why);
            }, entry && entry.applied));
            return object;
        };

        /**
         * A newer translation file (a live answer): bring every data object
         * already loaded up to it, swap labels with the new answers, and hand
         * the drawn rows to text fit. Returns what changed.
         */
        state.update = function (next) {
            var changed = { ops: 0, labels: 0, skipped: 0 };
            try { update(next, changed); }
            catch (e) { state.reportError("live update", e); }
            return changed;
        };

        function update(next, changed) {
            var previousLabels = state.labelText;
            var nextFiles = next.files || {};
            var nextLive = next.live || {};
            var nextLabels = labelTextOf(next);
            files = nextFiles;
            live = nextLive;
            index();
            if (state.display) {
                changed.ops = state.display.refresh();
            }
            Object.keys(state.display ? {} : loaded).forEach(function (key) {
                var entry = loaded[key];
                var wanted = opsFor(key) || [];
                var wantedText = wanted.map(function (op) { return JSON.stringify(op); });
                var wantedKeys = new Set(wantedText);
                var held = new Set(), blocked = [];
                function mismatch(op, why) {
                    try { log({ kind: "mismatch", file: key, at: op && op.at, op: op && op.op,
                                live: true, why: why }); }
                    catch (e) { state.reportError("live mismatch log", e); }
                }
                var keep = [];
                for (var i = entry.applied.length - 1; i >= 0; i--) {
                    var record = entry.applied[i];
                    var signature = JSON.stringify(record.op);
                    if (wantedKeys.has(signature)) {
                        held.add(signature);
                        keep.push(record);
                        continue;
                    }
                    if (!record.blocked) {
                        var why = editOne(entry.root, record.op, null, record);
                        if (!why) { changed.ops++; continue; }
                        record.blocked = why;
                        mismatch(record.op, why);
                    }
                    blocked.push(record.op.at);
                    changed.skipped++;
                    keep.push(record);
                }
                entry.applied = keep.reverse();
                var skipped = new Set();
                wanted.forEach(function (op, n) {
                    var signature = wantedText[n];
                    if (held.has(signature)) { return; }
                    if (!entry.skipped.has(signature) && !skipped.has(signature)) {
                        var at = op && op.at;
                        var overlaps = typeof at === "string" && blocked.some(function (path) {
                            return at === path || at.indexOf(path + "/") === 0 || path.indexOf(at + "/") === 0;
                        });
                        var why = overlaps ? "blocked_undo" : editOne(entry.root, op, entry.applied);
                        if (!why) { changed.ops++; held.add(signature); return; }
                        mismatch(op, why);
                    }
                    skipped.add(signature);
                    changed.skipped++;
                });
                entry.skipped = skipped;
            });
            var keys = Object.keys(nextLabels);
            if (keys.length !== Object.keys(previousLabels).length ||
                keys.some(function (key) { return previousLabels[key] !== nextLabels[key]; })) {
                swapper = makeSwapper(nextLabels, ranges || []);
                state.labelText = nextLabels;
                changed.labels = 1;
                if (state.display) { state.display.refresh(); }
            }
        }

        /** The translation file's key for a path or URL under a data folder. */
        state.fileKey = function (url) {
            if (typeof url !== "string" || url.indexOf("ata") < 0) { return null; }
            var path = url.replace(/\\/g, "/").replace(/[?#].*$/, "");
            try { path = decodeURIComponent(path); } catch (e) { /* Kept as written. */ }
            path = path.toLowerCase();
            var at = -1;
            while ((at = path.indexOf("data/", at + 1)) !== -1) {
                if (at === 0 || path.charAt(at - 1) === "/") {
                    var key = lowerKeys[path.slice(at)];
                    if (key) { return key; }
                }
            }
            return null;
        };

        function textOps(key) {
            var ops = opsFor(key);
            return (ops && ops.length && ops[0].op === "cell") ? ops : null;
        }

        /** A file read as text: cells patched, or a data file re-serialised. */
        state.patchString = function (key, text) {
            var ops = textOps(key);
            if (ops) {
                var started = now();
                var result = applyTextOps(text, ops, skipper(key));
                timing(key, started, ops.length, result);
                return result.text;
            }
            var bare = text.charCodeAt(0) === 0xfeff ? text.slice(1) : text;
            return JSON.stringify(state.patch(key, JSON.parse(bare)));
        };

        /** A file read as bytes. */
        state.patchBytes = function (key, bytes) {
            var ops = textOps(key);
            if (ops) {
                var started = now();
                var result = applyByteOps(bytes, ops, skipper(key));
                timing(key, started, ops.length, result);
                return result.bytes;
            }
            return encodeUtf8(state.patchString(key, decodeBytes(bytes, "utf-8")));
        };

        state.isText = function (key) { return textOps(key) !== null; };
        state.hasOps = function (key) { var ops = opsFor(key); return !!(ops && ops.length); };
        return state;
    }

    // ---- Load hooks ----

    function dataKey(url) {
        if (typeof url !== "string") { return null; }
        var match = /(?:^|[\/\\])data[\/\\]([^\/\\?#]+\.json)(?:[?#].*)?$/i.exec(url);
        if (!match) { return null; }
        try { return "data/" + decodeURIComponent(match[1]); }
        catch (e) { return null; }
    }

    function toBuffer(bytes, like) {
        if (typeof Buffer !== "undefined" && Buffer.isBuffer && Buffer.isBuffer(like)) {
            return Buffer.from(bytes.buffer, bytes.byteOffset, bytes.length);
        }
        return bytes;
    }

    /** NW.js file reads of plugin text files and data files. */
    function hookFs(fs, state) {
        if (!fs || fs.__rpgmrtLoadTime) { return; }
        fs.__rpgmrtLoadTime = true;
        function patched(key, data) {
            try {
                if (typeof data === "string") { return state.patchString(key, data); }
                if (isBytes(data)) { return toBuffer(state.patchBytes(key, data), data); }
            } catch (e) {
                state.reportError("file translation", e);
            }
            return data;
        }
        var readFileSync = fs.readFileSync;
        if (typeof readFileSync === "function") {
            fs.readFileSync = function (file) {
                var data = readFileSync.apply(this, arguments);
                var key = typeof file === "string" ? state.fileKey(file) : null;
                return key ? patched(key, data) : data;
            };
        }
        var readFile = fs.readFile;
        if (typeof readFile === "function") {
            fs.readFile = function (file) {
                var key = typeof file === "string" ? state.fileKey(file) : null;
                var last = arguments.length - 1;
                if (!key || typeof arguments[last] !== "function") { return readFile.apply(this, arguments); }
                var args = Array.prototype.slice.call(arguments);
                var done = args[last];
                args[last] = function (error, data) {
                    if (error) { return done.apply(this, arguments); }
                    return done.call(this, null, patched(key, data));
                };
                return readFile.apply(this, args);
            };
        }
        var promises = fs.promises;
        if (promises && typeof promises.readFile === "function") {
            var readPromise = promises.readFile;
            promises.readFile = function (file) {
                var key = typeof file === "string" ? state.fileKey(file) : null;
                var result = readPromise.apply(this, arguments);
                return key ? result.then(function (data) { return patched(key, data); }) : result;
            };
        }
    }

    /**
     * XMLHttpRequest and fetch: data files read outside DataManager get the
     * patched object serialised again; plugin text files get their cells
     * patched, as text or as bytes.
     */
    function hookRequests(global, state) {
        var XHR = global.XMLHttpRequest;
        if (XHR && XHR.prototype && !XHR.prototype.__rpgmrtLoadTime) {
            var proto = XHR.prototype;
            proto.__rpgmrtLoadTime = true;
            var textGetter = (Object.getOwnPropertyDescriptor(proto, "responseText") || {}).get;
            var responseGetter = (Object.getOwnPropertyDescriptor(proto, "response") || {}).get;
            var resetResponse = new WeakMap();
            var open = proto.open;
            proto.open = function (method, url) {
                try { patchRequest(this, url); }
                catch (e) { state.reportError("XHR setup", e); }
                return open.apply(this, arguments);
            };
            function patchRequest(xhr, url) {
                var reset = resetResponse.get(xhr);
                if (reset) {
                    reset();
                    resetResponse.delete(xhr);
                }
                var key = state.fileKey(String(url));
                var text = key !== null && state.isText(key);
                if (key && !text && state.inDataManager) { key = null; }
                if (key && state.hasOps(key) && textGetter) {
                    var cached = null, cachedBytes = null, patchedJson = false;
                    var patched = function () {
                        if (cached === null) {
                            var body = textGetter.call(xhr);
                            if (xhr.readyState !== 4 || typeof body !== "string" || !body) { return body; }
                            try { cached = state.patchString(key, body); }
                            catch (e) { cached = body; }
                        }
                        return cached;
                    };
                    var response = function () {
                        var type = xhr.responseType;
                        if (!type || type === "text") { return patched(); }
                        var raw = responseGetter ? responseGetter.call(xhr) : undefined;
                        if (type === "json" && !text && raw && xhr.readyState === 4 && !patchedJson) {
                            // Native XHR exposes only its parsed response in JSON mode.
                            patchedJson = true;
                            try { state.patch(key, raw); }
                            catch (e) { /* Keep the native response. */ }
                        }
                        if (type === "arraybuffer" && raw && xhr.readyState === 4) {
                            if (cachedBytes === null) {
                                try {
                                    var out = state.patchBytes(key, new Uint8Array(raw));
                                    cachedBytes = out.buffer.slice(out.byteOffset, out.byteOffset + out.length);
                                } catch (e) { cachedBytes = raw; }
                            }
                            return cachedBytes;
                        }
                        return raw;
                    };
                    var getters = { responseText: patched, response: response };
                    var names = Object.keys(getters);
                    var previous = {};
                    if (!names.every(function (name) {
                        var descriptor = previous[name] = Object.getOwnPropertyDescriptor(xhr, name);
                        return descriptor ? descriptor.configurable : Object.isExtensible(xhr);
                    })) { return; }
                    // open() also starts a new request on a reused XHR.
                    // Remove only the previous request's own translation hooks.
                    resetResponse.set(xhr, function () {
                        names.forEach(function (name) {
                            var descriptor = Object.getOwnPropertyDescriptor(xhr, name);
                            if (!descriptor || descriptor.get !== getters[name]) { return; }
                            if (!descriptor.configurable) { return; }
                            if (previous[name]) { Object.defineProperty(xhr, name, previous[name]); }
                            else { delete xhr[name]; }
                        });
                    });
                    names.forEach(function (name) {
                        Object.defineProperty(xhr, name, { configurable: true, get: getters[name] });
                    });
                }
            }
        }
        if (typeof global.fetch === "function" && typeof global.Response === "function" &&
            !global.fetch.__rpgmrtLoadTime) {
            var fetch = global.fetch;
            global.fetch = function (input) {
                var key = null;
                try {
                    var url = typeof input === "string" ? input : input && input.url;
                    key = state.fileKey(String(url));
                } catch (e) { state.reportError("fetch URL", e); }
                var request = fetch.apply(this, arguments);
                if (!key) { return request; }
                return request.then(function (response) {
                    return Promise.resolve().then(function () {
                        if (!response.ok) { return response; }
                        var init = { status: response.status, statusText: response.statusText,
                                     headers: response.headers };
                        var body = state.isText(key) ?
                            response.clone().arrayBuffer().then(function (buffer) {
                                return state.patchBytes(key, new Uint8Array(buffer));
                            }) :
                            response.clone().text().then(function (text) { return state.patchString(key, text); });
                        return body.then(function (patched) { return new global.Response(patched, init); });
                    }).catch(function (e) { state.reportError("fetch translation", e); return response; });
                });
            };
            global.fetch.__rpgmrtLoadTime = true;
        }
    }

    /** Before any other plugin runs: parameters, file and request hooks. */
    function installEarly(global, translation, ranges, log, options) {
        var state = prepare(global, translation, ranges, log);
        if (options && options.drawTime) {
            // Nothing the game holds is changed: parameters, files and data
            // stay original, and the answers are paired with them for drawing.
            state.display = makeDisplay(global, state, ranges || [], log, options);
            state.display.start();
            var swapLabels = state.labelSwap;
            // A single character is a glyph drawn on its own (a message
            // typed out): labels only, as in load-time mode.
            state.swap = function (text) {
                try {
                    return swapLabels(typeof text === "string" && text.length > 1 ? state.display.display(text) : text);
                } catch (e) { state.reportError("label swap", e); return text; }
            };
            state.exact = function (text) {
                try {
                    var answer = state.display.exact(text);
                    return answer !== null ? answer : text;
                } catch (e) { state.reportError("exact label swap", e); return text; }
            };
            state.late = function () {
                state.late = function () {};
                installDisplayData(global, state);
                installDisplay(global, state);
                installDisplayContext(global, state);
                installLabels(global, state);
                state.display.fill();
            };
            return state;
        }
        var params = (translation.files || {})["js/plugins.js"];
        if (params && params.length) {
            var started = now();
            var result = applyParameters(global.PluginManager, params, function (op, why) {
                var plugin = String(op.plugin).replace(/~/g, "~0").replace(/\//g, "~1");
                log({ kind: "mismatch", file: "js/plugins.js", at: "/" + plugin + op.at, op: op.op, why: why });
            });
            log({ kind: "timing", file: "js/plugins.js", ms: Math.round((now() - started) * 1000) / 1000,
                  ops: params.length, applied: result.applied, skipped: result.skipped });
        }
        hookFs(options && options.fs, state);
        hookRequests(global, state);
        state.late = function () {
            state.late = function () {};
            installData(global, state);
            installDisplayContext(global, state);
            installLabels(global, state);
        };
        return state;
    }

    /** Everything at once: the early part, then the data and draw hooks. */
    function install(global, translation, ranges, log, options) {
        var state = installEarly(global, translation, ranges, log, options);
        state.late();
        return state;
    }

    function installData(global, state) {
        var DM = global.DataManager;
        var pending = Object.create(null);
        var current = null;
        if (!DM) { return; }
        var loadDataFile = DM.loadDataFile;
        DM.loadDataFile = function (name, src) {
            pending[name] = src;
            state.inDataManager++;
            try { return loadDataFile.apply(this, arguments); }
            finally { state.inDataManager--; }
        };
        // MZ parses in onXhrLoad and hands the object to onLoad.
        if (typeof DM.onXhrLoad === "function") {
            var onXhrLoad = DM.onXhrLoad;
            DM.onXhrLoad = function (xhr, name, src) {
                var previous = current;
                current = { name: name, src: src };
                try { return onXhrLoad.apply(this, arguments); }
                finally { current = previous; }
            };
        }
        var onLoad = DM.onLoad;
        DM.onLoad = function (object) {
            try {
                var src = pendingSource(global, pending, current, object);
                if (src !== null) { state.patch("data/" + src, object, true); }
            } catch (e) { state.reportError("data load", e); }
            return onLoad.apply(this, arguments);
        };
    }

    function pendingSource(global, pending, current, object) {
        function matches(name) {
            return global[name] === object;
        }
        if (current && matches(current.name)) {
            delete pending[current.name];
            return current.src;
        }
        for (var name in pending) {
            if (matches(name)) {
                var src = pending[name];
                delete pending[name];
                return src;
            }
        }
        return null;
    }

    // ---- Labels at draw time ----

    function installLabels(global, state) {
        var profile = state.profile;
        var has = Object.prototype.hasOwnProperty;
        function timed(fn) {
            return function (text) {
                try {
                    if (!profile.on) { return fn.apply(this, arguments); }
                    var started = now();
                    try { return fn.apply(this, arguments); }
                    finally { profile.ms += now() - started; profile.calls++; }
                } catch (e) { state.reportError("label draw", e); return text; }
            };
        }
        var swap = timed(state.swap);
        var exact = timed(function (text) {
            if (has.call(state.labelText, text)) { return state.labelText[text]; }
            return state.exact ? state.exact(text) : text;
        });
        var before = state.before ? timed(state.before) : null;
        var context = state.context;

        var Window_Base = global.Window_Base;
        function wrapConvert(proto) {
            var convert = proto.convertEscapeCharacters;
            if (typeof convert !== "function" || convert.__rpgmrtLabels) { return; }
            var wrapped = function (raw) {
                // Outside the display context the caller is the game's own
                // code: it gets the engine's result, untouched.
                if (!context.convert) { return convert.apply(this, arguments); }
                if (before && typeof raw === "string") { arguments[0] = before.call(this, raw); }
                var text = convert.apply(this, arguments);
                return typeof text === "string" ? swap(text) : text;
            };
            wrapped.__rpgmrtLabels = true;
            proto.convertEscapeCharacters = wrapped;
        }
        if (Window_Base && Window_Base.prototype) {
            wrapConvert(Window_Base.prototype);
            // Subclasses that override the conversion without calling the
            // base version at its current value.
            Object.getOwnPropertyNames(global).forEach(function (name) {
                if (!/^Window_/.test(name) || name === "Window_Base") { return; }
                var ctor;
                try { ctor = global[name]; } catch (e) { return; }
                if (typeof ctor === "function" && ctor.prototype instanceof Window_Base &&
                    Object.prototype.hasOwnProperty.call(ctor.prototype, "convertEscapeCharacters")) {
                    wrapConvert(ctor.prototype);
                }
            });
            var drawText = Window_Base.prototype.drawText;
            if (typeof drawText === "function") {
                Window_Base.prototype.drawText = function (text) {
                    if (typeof text === "string") { arguments[0] = state.swapped = swap(text); }
                    try { return drawText.apply(this, arguments); }
                    finally { state.swapped = null; }
                };
            }
        }
        var bitmapHooks = rpgmrtDrawTextHooks(global.Bitmap);
        if (bitmapHooks) {
            bitmapHooks.use(function (bitmapDraw) {
                return function (text) {
                    // Already swapped by the window's drawText on its way here.
                    if (typeof text === "string" && text !== state.swapped) { arguments[0] = swap(text); }
                    state.drawing++;
                    context.depth++;
                    try { return bitmapDraw.apply(this, arguments); }
                    finally { state.drawing--; context.depth--; }
                };
            });
        }
        // PIXI.Text (MV's pixi v4, MZ's v5): the label is swapped while the
        // text is rendered, and `text` still reads the original.
        var PIXI = global.PIXI;
        var TextClass = PIXI && PIXI.Text;
        if (TextClass && TextClass.prototype && typeof TextClass.prototype.updateText === "function") {
            var updateText = TextClass.prototype.updateText;
            TextClass.prototype.updateText = function () {
                var original, drawn, replaced = false;
                try {
                    original = this._text;
                    drawn = typeof original === "string" ? swap(original) : original;
                    if (drawn !== original) { this._text = drawn; replaced = true; }
                } catch (e) { state.reportError("PIXI label swap", e); }
                state.drawing++;
                context.depth++;
                try { return updateText.apply(this, arguments); }
                finally {
                    state.drawing--;
                    context.depth--;
                    if (replaced) {
                        try {
                            this._text = original;
                        } catch (e) { state.reportError("PIXI label restore", e); }
                    }
                }
            };
        }
        // Plugins drawing straight to a canvas: only exact known labels, and
        // never text the hooks above already handled.
        var Context = global.CanvasRenderingContext2D;
        if (Context && Context.prototype) {
            ["fillText", "strokeText"].forEach(function (name) {
                var draw = Context.prototype[name];
                if (typeof draw !== "function" || draw.__rpgmrtLabels) { return; }
                var wrapped = function (text) {
                    if (!state.drawing && typeof text === "string") { arguments[0] = exact(text); }
                    context.depth++;
                    try { return draw.apply(this, arguments); }
                    finally { context.depth--; }
                };
                wrapped.__rpgmrtLabels = true;
                Context.prototype[name] = wrapped;
            });
        }
        var Scene_Boot = global.Scene_Boot;
        if (Scene_Boot && Scene_Boot.prototype &&
            typeof Scene_Boot.prototype.updateDocumentTitle === "function") {
            var updateTitle = Scene_Boot.prototype.updateDocumentTitle;
            Scene_Boot.prototype.updateDocumentTitle = function () {
                var result = updateTitle.apply(this, arguments);
                try {
                    if (typeof document !== "undefined" && document.title) {
                        document.title = state.swap(document.title);
                    }
                } catch (e) { state.reportError("document label swap", e); }
                return result;
            };
        }
    }

    // ---- Draw-time mode: every translation applied where text is drawn ----
    //
    // The game's memory keeps every original value: no data object, plugin
    // parameter or plugin text file is changed. Each operation is paired
    // with the original it would replace, as text reaches the screen:
    // message blocks and scrolling text (the 401/405 lines of a 101/105 as
    // one block), choices, and every other string (descriptions, templates,
    // plugin parameters and cells, string literals in Script commands).
    // Where the engine says which command is showing (a message, choices or
    // scrolling text), the answer for that location is used; otherwise the
    // most common answer for the original.

    function pointerOf(path) {
        return path.length ? "/" + path.map(function (part) {
            return String(part).replace(/~/g, "~0").replace(/\//g, "~1");
        }).join("/") : "";
    }

    // Draw-only lookup uses the values the game exposes for rendering.
    function readDrawPath(root, path) {
        var parent = null, key = null, current = root;
        for (var i = 0; i < path.length; i++) {
            if (current === null || typeof current !== "object") { return null; }
            var segment = path[i];
            if (Array.isArray(current)) {
                if (!/^(0|[1-9][0-9]*)$/.test(segment)) { return null; }
                segment = Number(segment);
                if (segment >= current.length) { return null; }
            } else if (!Object.prototype.hasOwnProperty.call(current, segment)) {
                return null;
            }
            parent = current;
            key = segment;
            current = current[segment];
        }
        return { parent: parent, key: key, value: current };
    }

    function isCommandList(value) {
        var first = Array.isArray(value) && value.length ? value[0] : null;
        return first !== null && typeof first === "object" && typeof first.code === "number" &&
            Array.isArray(first.parameters);
    }

    /** The event command list an operation falls in: its path, or null. */
    function listPathOf(root, path, op) {
        if (op.op === "splice") {
            var whole = readDrawPath(root, path);
            return whole && isCommandList(whole.value) ? path : null;
        }
        for (var k = path.length - 2; k >= 1; k--) {
            if (!/^(0|[1-9][0-9]*)$/.test(path[k])) { continue; }
            var found = readDrawPath(root, path.slice(0, k));
            if (found && isCommandList(found.value)) { return path.slice(0, k); }
        }
        return null;
    }

    function unescapeLiteral(text) {
        return text.replace(/\\(.)/g, function (all, ch) {
            return ch === "n" ? "\n" : ch === "t" ? "\t" : ch;
        });
    }

    var LITERAL = /(["'`])((?:\\[\s\S]|(?!\1)[^\\\n])*)\1/g;
    function literalsOf(code) {
        var out = [], match;
        LITERAL.lastIndex = 0;
        while ((match = LITERAL.exec(code))) { out.push(unescapeLiteral(match[2])); }
        return out;
    }

    var NOTETAG = /<([^<>:\n]+):([^<>\n]*)>/g;
    function tagsOf(text) {
        var out = [], match;
        NOTETAG.lastIndex = 0;
        while ((match = NOTETAG.exec(text))) { out.push([match[1], match[2]]); }
        return out;
    }

    /** One changed string: the whole value, and the pieces a game draws on their own. */
    function pairStrings(a, b, where, out, kind) {
        if (kind === "code") {
            var la = literalsOf(a), lb = literalsOf(b);
            if (la.length === lb.length) {
                la.forEach(function (text, i) {
                    if (text !== lb[i]) { out.push({ k: "field", from: text, to: lb[i], where: where }); }
                });
            }
            return;
        }
        out.push({ k: kind || "field", from: a, to: b, where: where });
        if (kind && kind !== "field") { return; }
        if (/^[\[{]/.test(a) && /^[\[{]/.test(b)) {
            var pa, pb;
            try { pa = JSON.parse(a); pb = JSON.parse(b); } catch (e) { pa = pb = null; }
            if (pa !== null && typeof pa === "object") { pairValues(pa, pb, where, out); }
        }
        if (a.indexOf("\\n") >= 0 && b.indexOf("\\n") >= 0) {
            out.push({ k: "field", from: a.replace(/\\n/g, "\n"), to: b.replace(/\\n/g, "\n"), where: where });
        }
        var linesA = a.split("\n"), linesB = b.split("\n");
        if (linesA.length > 1 && linesA.length === linesB.length) {
            linesA.forEach(function (line, i) {
                if (line !== linesB[i] && line.trim()) {
                    out.push({ k: "field", from: line, to: linesB[i], where: where });
                }
            });
        }
        var tagsA = tagsOf(a), tagsB = tagsOf(b);
        if (tagsA.length && tagsA.length === tagsB.length) {
            tagsA.forEach(function (tag, i) {
                if (tag[0] === tagsB[i][0] && tag[1] !== tagsB[i][1] && tag[1].trim()) {
                    out.push({ k: "field", from: tag[1], to: tagsB[i][1], where: where });
                }
            });
        }
    }

    function pairValues(a, b, where, out, kind) {
        if (typeof a === "string" && typeof b === "string") {
            if (a !== b) { pairStrings(a, b, where, out, kind); }
            return;
        }
        if (Array.isArray(a) && Array.isArray(b)) {
            if (a.length === b.length) {
                for (var i = 0; i < a.length; i++) { pairValues(a[i], b[i], where + "/" + i, out, kind); }
            }
            return;
        }
        if (a !== null && b !== null && typeof a === "object" && typeof b === "object") {
            Object.keys(a).forEach(function (key) {
                if (Object.prototype.hasOwnProperty.call(b, key)) {
                    pairValues(a[key], b[key], where + pointerOf([key]), out, kind);
                }
            });
        }
    }

    /** A command list as units: a command with its continuation lines (401 after 101, 405 after 105). */
    function unitsOf(list) {
        var units = [], current = null;
        for (var i = 0; i < list.length; i++) {
            var command = list[i];
            var code = command && command.code;
            if (current && ((code === 401 && current.code === 101) || (code === 405 && current.code === 105))) {
                current.lines.push(String(command.parameters && command.parameters[0]));
                continue;
            }
            current = { code: code, index: i, command: command, lines: [] };
            units.push(current);
        }
        return units;
    }

    // Commands holding code: their string literals are what a game draws.
    var CODE_COMMANDS = { 355: true, 655: true, 111: true, 122: true };

    function makeDisplay(global, state, ranges, log, options) {
        var has = Object.prototype.hasOwnProperty;
        var tables = { block: Object.create(null), choice: Object.create(null), field: Object.create(null) };
        var rowsBy = Object.create(null);     // file key → its rows
        var signature = Object.create(null);  // file key → its operations, as text
        var loaded = Object.create(null);     // file key → the object the game holds
        var places = new WeakMap();           // command list → index → its answer
        var reported = Object.create(null);   // what the local log already has
        var templates = null;
        var maxBlockLines = 1;
        var cache = new Map();
        var queue = [];
        var filling = false;
        var stats = { rows: 0, ambiguous: 0, unpaired: 0 };
        var read = options.read;
        var schedule = options.schedule || function (fn) { setTimeout(fn, 16); };

        function tableOf(kind) {
            return (kind === "block" || kind === "scroll") ? tables.block :
                kind === "choice" ? tables.choice : tables.field;
        }

        function changeRows(rows, sign) {
            rows.forEach(function (row) {
                var table = tableOf(row.k);
                var entry = table[row.from];
                if (!entry) {
                    if (sign < 0) { return; }
                    entry = table[row.from] = { answers: Object.create(null), where: Object.create(null),
                                                best: null, suffix: false };
                }
                entry.answers[row.to] = (entry.answers[row.to] || 0) + sign;
                if (sign > 0 && !entry.where[row.to]) { entry.where[row.to] = row.where; }
                if (entry.answers[row.to] <= 0) { delete entry.answers[row.to]; delete entry.where[row.to]; }
                if (row.suffix) { entry.suffix = true; }
                var best = null, count = 0;
                Object.keys(entry.answers).forEach(function (to) {
                    if (entry.answers[to] > count) { best = to; count = entry.answers[to]; }
                });
                if (best === null) { delete table[row.from]; } else { entry.best = best; }
                if (table === tables.block) {
                    maxBlockLines = Math.max(maxBlockLines, row.from.split("\n").length);
                }
                stats.rows += sign;
            });
            cache.clear();
            templates = null;
        }

        function setRows(key, rows) {
            if (rowsBy[key]) { changeRows(rowsBy[key], -1); }
            rowsBy[key] = rows;
            changeRows(rows, 1);
        }

        function skipped(key, at, op, why) {
            var id = key + "\u0000" + at;
            if (reported[id]) { return; }
            reported[id] = true;
            log({ kind: "mismatch", file: key, at: at, op: op, why: why || "hash" });
        }

        function placeOf(list, index) {
            var map = places.get(list);
            if (!map) { map = Object.create(null); places.set(list, map); }
            return map[index] || (map[index] = {});
        }

        function pairCommands(original, next, key, at, out, live) {
            var a = unitsOf(original), b = unitsOf(next);
            var same = a.length === b.length && a.every(function (unit, i) { return unit.code === b[i].code; });
            if (!same) {
                stats.unpaired++;
                if (!reported["unpaired\u0000" + key + at]) {
                    reported["unpaired\u0000" + key + at] = true;
                    log({ kind: "unpaired", file: key, at: at });
                }
                return;
            }
            a.forEach(function (unit, i) {
                var other = b[i];
                var where = key + ":" + at + "/" + unit.index;
                var params = unit.command.parameters || [], nextParams = other.command.parameters || [];
                if (unit.code === 101 || unit.code === 105) {
                    var from = unit.lines.join("\n"), to = other.lines.join("\n");
                    if (from !== to) {
                        var kind = unit.code === 101 ? "block" : "scroll";
                        out.push({ k: kind, from: from, to: to, where: where });
                        if (live) { placeOf(original, unit.index)[kind] = { from: from, to: to }; }
                    }
                    pairValues(params, nextParams, where + "/parameters", out);
                } else if (unit.code === 102) {
                    var choices = params[0], answers = nextParams[0];
                    if (Array.isArray(choices) && Array.isArray(answers) && choices.length === answers.length) {
                        var changed = false;
                        choices.forEach(function (choice, n) {
                            if (typeof choice === "string" && typeof answers[n] === "string" && choice !== answers[n]) {
                                out.push({ k: "choice", from: choice, to: answers[n], where: where });
                                changed = true;
                            }
                        });
                        if (changed && live) {
                            placeOf(original, unit.index).choices = { from: choices.slice(), to: answers.slice() };
                        }
                    }
                } else {
                    pairValues(params, nextParams, where + "/parameters", out,
                               CODE_COMMANDS[unit.code] ? "code" : undefined);
                }
            });
        }

        /** Pair a data file's operations with the originals in `root`; nothing in `root` changes. */
        function pairData(key, root, live) {
            var ops = state.opsFor(key) || [];
            var out = [], groups = [], byList = Object.create(null);
            ops.forEach(function (op) {
                try { pairOp(op); }
                catch (e) { skipped(key, op && op.at, op && op.op, skipReason(e)); }
            });
            function pairOp(op) {
                if (op.op !== "set" && op.op !== "splice") { return; }
                var path = parsePointer(op.at);
                if (!path) { skipped(key, op.at, op.op); return; }
                var listPath = listPathOf(root, path, op);
                if (!listPath) {
                    var found = readDrawPath(root, path);
                    if (found && op.op === "set" && wasHash(found.value, true) === op.was) {
                        var where = key + ":" + op.at;
                        var before = out.length;
                        pairValues(found.value, op.to, where, out);
                        if (/^data\/(Skills|Items|States)\.json$/i.test(key) && /\/message[1-4]$/.test(op.at)) {
                            for (var i = before; i < out.length; i++) { out[i].suffix = true; }
                        }
                    } else {
                        skipped(key, op.at, op.op);
                    }
                    return;
                }
                var listKey = pointerOf(listPath);
                if (!byList[listKey]) { byList[listKey] = { path: listPath, ops: [] }; groups.push(byList[listKey]); }
                byList[listKey].ops.push({ op: op, rest: path.slice(listPath.length) });
            }
            groups.forEach(function (group) {
                try {
                    var list = readDrawPath(root, group.path).value;
                    var holder = { l: JSON.parse(JSON.stringify(list)) };
                    group.ops.forEach(function (item) {
                        var op = item.op;
                        var relative = { op: op.op, at: pointerOf(["l"].concat(item.rest)), was: op.was, to: op.to,
                                         index: op.index, remove: op.remove, insert: op.insert };
                        if (editOne(holder, relative)) { skipped(key, op.at, op.op); }
                    });
                    pairCommands(list, holder.l, key, pointerOf(group.path), out, live);
                } catch (e) {
                    group.ops.forEach(function (item) { skipped(key, item.op.at, item.op.op, skipReason(e)); });
                }
            });
            return out;
        }

        function deepValue(value, path, index) {
            if (index === path.length) { return value; }
            if (typeof value === "string") {
                try { value = JSON.parse(value); } catch (e) { return FAIL; }
            }
            if (value === null || typeof value !== "object" || !has.call(value, path[index])) { return FAIL; }
            return deepValue(value[path[index]], path, index + 1);
        }

        function pairParameters() {
            var key = "js/plugins.js";
            var ops = state.opsFor(key) || [];
            var out = [];
            ops.forEach(function (op) {
                var at;
                try {
                    var plugin = op.plugin.replace(/~/g, "~0").replace(/\//g, "~1");
                    at = "/" + plugin + op.at;
                    var store = global.PluginManager && global.PluginManager._parameters;
                    var params = store && store[op.plugin.toLowerCase()];
                    var path = parsePointer(op.at);
                    var value = path && path.length ? deepValue(params, path, 0) : FAIL;
                    if (value !== FAIL && wasHash(value, true) === op.was) {
                        pairValues(value, op.to, key + ":" + at, out);
                    } else {
                        skipped(key, at, op.op);
                    }
                } catch (e) { skipped(key, at, op && op.op, skipReason(e)); }
            });
            setRows(key, out);
        }

        function unquote(cell) {
            return /^"[\s\S]*"$/.test(cell) ? cell.slice(1, -1).replace(/""/g, "\"") : cell;
        }

        function pairText(key) {
            var ops = state.opsFor(key) || [];
            var raw = read ? read(key, ops.length ? ops[0].charset : null) : null;
            if (typeof raw !== "string") { return; }
            var body = raw.charCodeAt(0) === 0xfeff ? raw.slice(1) : raw;
            var out = [];
            ops.forEach(function (op) {
                var cell = (op.op === "cell" && op.start >= 0 && op.end <= body.length) ? body.slice(op.start, op.end) : null;
                if (cell !== null && wasHash(cell) === op.was) {
                    var from = unquote(cell), to = unquote(op.to);
                    if (from !== to) { pairStrings(from, to, key + ":/" + op.row + "/" + op.col, out); }
                } else {
                    skipped(key, "/" + op.row + "/" + op.col, op.op);
                }
            });
            setRows(key, out);
        }

        function isTextKey(key) {
            var ops = state.opsFor(key);
            return !!(ops && ops.length && ops[0].op === "cell");
        }

        /** Every file with operations: plugin text files now, data files the game has not loaded in the background. */
        function fill() {
            queue = [];
            state.fileKeys().forEach(function (key) {
                if (key === "js/plugins.js") { return; }
                if (isTextKey(key)) { pairText(key); }
                else if (!loaded[key]) { queue.push(key); }
            });
            if (!filling) { filling = true; schedule(step); }
        }

        function step() {
            try { scanNext(); }
            catch (e) { state.reportError("draw-time background pairing", e); }
            if (filling) {
                try { schedule(step); }
                catch (e) { filling = false; state.reportError("draw-time scheduling", e); }
            }
        }

        function scanNext() {
            var key = queue.shift();
            if (key === undefined) {
                filling = false;
                reportAmbiguous();
                return;
            }
            if (!loaded[key] && read) {
                var raw = read(key, null);
                if (typeof raw === "string") {
                    var object = JSON.parse(raw.charCodeAt(0) === 0xfeff ? raw.slice(1) : raw);
                    if (!loaded[key]) { setRows(key, pairData(key, object, false)); }
                }
            }
        }

        /** Originals with different answers by location, once each, without their text. */
        function reportAmbiguous() {
            var count = 0;
            [tables.block, tables.choice, tables.field].forEach(function (table) {
                Object.keys(table).forEach(function (from) {
                    var entry = table[from];
                    var answers = Object.keys(entry.answers);
                    if (answers.length < 2) { return; }
                    count++;
                    var where = entry.where[entry.best] || "";
                    var cut = where.indexOf(":");
                    var id = "ambiguous\u0000" + where;
                    if (reported[id]) { return; }
                    reported[id] = true;
                    var locations = 0;
                    answers.forEach(function (to) { locations += entry.answers[to]; });
                    log({ kind: "ambiguous", file: cut > 0 ? where.slice(0, cut) : where,
                          at: cut > 0 ? where.slice(cut + 1) : "", answers: answers.length, locations: locations });
                });
            });
            stats.ambiguous = count;
        }

        // ---- Lookups ----

        function hasSource(text) {
            if (!ranges.length) { return true; }
            for (var i = 0; i < text.length; i++) {
                if (inRanges(ranges, codeAt(text, i))) { return true; }
            }
            return false;
        }

        function best(table, text) {
            var entry = table[text];
            return entry ? entry.best : null;
        }

        function escapeRe(text) { return text.replace(/[.*+?^${}()|[\]\\]/g, "\\$&"); }

        function buildTemplates() {
            templates = [];
            Object.keys(tables.field).forEach(function (from) {
                var entry = tables.field[from];
                var slots = from.match(/%[1-9]/g);
                if (!slots && !entry.suffix) { return; }
                var literal = from.replace(/%[1-9]/g, "");
                if (ranges.length ? !hasSource(literal) : literal.trim().length < 2) { return; }
                var order = [], source = "^";
                if (entry.suffix && !/^%[1-9]/.test(from)) { source += "([\\s\\S]*?)"; order.push(0); }
                from.split(/(%[1-9])/).forEach(function (part) {
                    if (/^%[1-9]$/.test(part)) { source += "([\\s\\S]*?)"; order.push(Number(part.charAt(1))); }
                    else { source += escapeRe(part); }
                });
                try {
                    templates.push({ re: new RegExp(source + "$"), order: order, to: entry.best, size: literal.length });
                } catch (e) { /* An unusable template is left to the other lookups. */ }
            });
            templates.sort(function (x, y) { return y.size - x.size; });
        }

        function piece(text) {
            var answer = best(tables.field, text);
            return state.labelSwap(answer !== null ? answer : text);
        }

        /** A line built from a template: the template swapped, its slots filled with swapped labels. */
        function template(line) {
            if (templates === null) { buildTemplates(); }
            for (var i = 0; i < templates.length; i++) {
                var t = templates[i];
                var match = t.re.exec(line);
                if (!match) { continue; }
                var values = Object.create(null), prefix = "", ok = true;
                for (var j = 0; j < t.order.length && ok; j++) {
                    var value = piece(match[j + 1]);
                    if (ranges.length && hasSource(value)) { ok = false; }
                    else if (t.order[j] === 0) { prefix = value; }
                    else { values[t.order[j]] = value; }
                }
                if (!ok) { continue; }
                return prefix + t.to.replace(/%([1-9])/g, function (all, n) {
                    return values[n] !== undefined ? values[n] : all;
                });
            }
            return null;
        }

        function line(text) {
            var answer = best(tables.field, text);
            if (answer === null) { answer = best(tables.block, text); }
            if (answer === null) { answer = best(tables.choice, text); }
            if (answer === null) { answer = template(text); }
            if (answer === null) {
                var edges = /^(\s*)([\s\S]*?)(\s*)$/.exec(text);
                if ((edges[1] || edges[3]) && edges[2]) {
                    var inner = best(tables.field, edges[2]);
                    if (inner === null) { inner = best(tables.block, edges[2]); }
                    if (inner !== null) { answer = edges[1] + inner + edges[3]; }
                }
            }
            return answer === null ? text : answer;
        }

        /** Several lines: the longest known blocks first, then line by line. */
        function lines(text) {
            var parts = text.split("\n"), out = [];
            for (var i = 0; i < parts.length;) {
                var taken = 0;
                for (var n = Math.min(maxBlockLines, parts.length - i); n >= 2 && !taken; n--) {
                    var joined = parts.slice(i, i + n).join("\n");
                    var answer = best(tables.block, joined);
                    if (answer === null) { answer = best(tables.field, joined); }
                    if (answer !== null) { out.push(answer); taken = n; }
                }
                if (!taken) { out.push(hasSource(parts[i]) ? line(parts[i]) : parts[i]); taken = 1; }
                i += taken;
            }
            return out.join("\n");
        }

        function compute(text) {
            if (!hasSource(text)) { return text; }
            var answer = best(tables.field, text);
            if (answer === null) { answer = best(tables.block, text); }
            if (answer !== null) { return answer; }
            return text.indexOf("\n") >= 0 ? lines(text) : line(text);
        }

        /** Text as it reaches the screen, before labels are swapped. */
        function display(text) {
            if (typeof text !== "string" || !text) { return text; }
            var hit = cache.get(text);
            if (hit !== undefined) { return hit; }
            var result = compute(text);
            if (cache.size > 4096) { cache.clear(); }
            cache.set(text, result);
            return result;
        }

        /** A whole known string only, for text drawn straight to a canvas. */
        function exact(text) {
            var answer = best(tables.field, text);
            if (answer === null) { answer = best(tables.block, text); }
            if (answer === null) { answer = best(tables.choice, text); }
            return answer;
        }

        /** The place at a location, or at any of several: `at` is one `{list, index}` or a list of them. */
        function placesAt(at) {
            var out = [];
            (Array.isArray(at) ? at : [at]).forEach(function (one) {
                var map = one && one.list && places.get(one.list);
                var place = map && map[one.index];
                if (place) { out.push(place); }
            });
            return out;
        }

        /** The message or scrolling text the interpreter is showing, by its location first. */
        function message(text, at) {
            var found = placesAt(at);
            for (var i = 0; i < found.length; i++) {
                var known = found[i].block || found[i].scroll;
                if (known && known.from === text) { return known.to; }
            }
            return display(text);
        }

        function choices(list, at) {
            var found = placesAt(at);
            for (var i = 0; i < found.length; i++) {
                var place = found[i];
                if (place.choices && place.choices.from.length === list.length &&
                    place.choices.from.every(function (choice, n) { return choice === list[n]; })) {
                    return place.choices.to.slice();
                }
            }
            return list.map(function (choice) {
                if (typeof choice !== "string") { return choice; }
                var answer = best(tables.choice, choice);
                return answer !== null ? answer : display(choice);
            });
        }

        /** The game loaded a data file: pair it, with the locations of its command lists. */
        function loadedData(key, object) {
            if (/^data\/Map\d+\.json$/i.test(key)) {
                Object.keys(loaded).forEach(function (name) {
                    if (/^data\/Map\d+\.json$/i.test(name)) { delete loaded[name]; }
                });
            }
            loaded[key] = object;
            var started = now();
            var ops = state.opsFor(key) || [];
            signature[key] = JSON.stringify(ops);
            if (!ops.length) { return; }
            var rows = pairData(key, object, true);
            setRows(key, rows);
            log({ kind: "timing", file: key, ms: Math.round((now() - started) * 1000) / 1000,
                  ops: ops.length, applied: 0, skipped: 0, rows: rows.length });
        }

        /** A newer translation file: pair everything again. Returns how many files changed. */
        function refresh() {
            var changed = 0;
            state.fileKeys().concat(Object.keys(signature)).forEach(function (key) {
                var text = JSON.stringify(state.opsFor(key) || []);
                if (signature[key] !== text) { changed++; signature[key] = text; }
            });
            Object.keys(rowsBy).forEach(function (key) { changeRows(rowsBy[key], -1); });
            rowsBy = Object.create(null);
            places = new WeakMap();
            stats.rows = 0;
            maxBlockLines = 1;
            pairParameters();
            Object.keys(loaded).forEach(function (key) { setRows(key, pairData(key, loaded[key], true)); });
            fill();
            return changed;
        }

        function start() {
            state.fileKeys().forEach(function (key) { signature[key] = JSON.stringify(state.opsFor(key) || []); });
            pairParameters();
        }

        return {
            start: start, fill: fill, loadedData: loadedData,
            refresh: function () {
                try { return refresh(); }
                catch (e) { state.reportError("display refresh", e); return 0; }
            },
            display: display, exact: exact, message: message, choices: choices,
            stats: function () {
                var bytes = 0, entries = 0;
                [tables.block, tables.choice, tables.field].forEach(function (table) {
                    Object.keys(table).forEach(function (from) {
                        entries++;
                        bytes += 2 * from.length;
                        Object.keys(table[from].answers).forEach(function (to) { bytes += 2 * to.length; });
                    });
                });
                return { blocks: Object.keys(tables.block).length, choices: Object.keys(tables.choice).length,
                         fields: Object.keys(tables.field).length, templates: templates ? templates.length : null,
                         entries: entries, rows: stats.rows, text_bytes: bytes, ambiguous: stats.ambiguous,
                         unpaired: stats.unpaired, pending: queue.length };
            }
        };
    }

    /** Draw-time: pair each data file the game loads, without changing it. */
    function installDisplayData(global, state) {
        var DM = global.DataManager;
        if (!DM) { return; }
        var pending = Object.create(null);
        var current = null;
        var loadDataFile = DM.loadDataFile;
        DM.loadDataFile = function (name, src) {
            pending[name] = src;
            return loadDataFile.apply(this, arguments);
        };
        if (typeof DM.onXhrLoad === "function") {
            var onXhrLoad = DM.onXhrLoad;
            DM.onXhrLoad = function (xhr, name, src) {
                var previous = current;
                current = { name: name, src: src };
                try { return onXhrLoad.apply(this, arguments); }
                finally { current = previous; }
            };
        }
        var onLoad = DM.onLoad;
        DM.onLoad = function (object) {
            var src = null;
            try { src = pendingSource(global, pending, current, object); }
            catch (e) { state.reportError("display data source", e); }
            var result = onLoad.apply(this, arguments);
            try {
                if (src !== null) { state.display.loadedData("data/" + src, object); }
            } catch (e) { state.reportError("display data load", e); }
            return result;
        };
    }

    /**
     * Draw-time message and choice substitutions at the renderer's inputs.
     * Keep the authored values in the message getters and command list.
     */
    function installDisplay(global, state) {
        var display = state.display;
        // Where the interpreters are, read when the text is shown: each
        // running interpreter (the map's, the troop's, common and parallel
        // events', and their child interpreters) stepped back from its index
        // to the message, scrolling text or choices it shows. No interpreter
        // command is replaced, so a plugin that owns one keeps its identity.
        var HEADS = { 101: true, 105: true, 102: true };
        var LINES = { 401: true, 405: true };
        function interpreters() {
            var out = [];
            function chain(interpreter) {
                var seen = [];
                while (interpreter && typeof interpreter === "object" && seen.indexOf(interpreter) < 0 &&
                       seen.length < 64) {
                    seen.push(interpreter);
                    interpreter = interpreter._childInterpreter;
                }
                for (var i = seen.length - 1; i >= 0; i--) { out.push(seen[i]); }
            }
            function each(owners) {
                if (!owners || typeof owners.length !== "number") { return; }
                for (var i = 0; i < owners.length; i++) { if (owners[i]) { chain(owners[i]._interpreter); } }
            }
            var map = global.$gameMap, troop = global.$gameTroop;
            if (map) { chain(map._interpreter); }
            if (troop) { chain(troop._interpreter); }
            if (map) { each(map._commonEvents); each(map._events); }
            return out;
        }
        function located(codes) {
            var found = [];
            try {
                interpreters().forEach(function (interpreter) {
                    var list = interpreter._list, index = interpreter._index;
                    if (!Array.isArray(list) || typeof index !== "number" || index < 0) { return; }
                    for (var i = Math.min(index, list.length - 1); i >= 0; i--) {
                        var code = list[i] && list[i].code;
                        if (codes[code]) { found.push({ list: list, index: i }); }
                        if (i < index && (code === 101 || code === 105)) { break; }
                        if (i < index && !HEADS[code] && !LINES[code]) { break; }
                    }
                });
            } catch (e) { /* An interpreter in an unexpected shape gives no location. */ }
            return found;
        }
        var TEXT = { 101: true, 105: true }, CHOICES = { 102: true };
        var messageWindows = [global.Window_Message, global.Window_ScrollText].filter(function (ctor) {
            return typeof ctor === "function";
        });
        state.messageText = function (win, text) {
            var message = global.$gameMessage;
            if (message && Array.isArray(message._texts) &&
                messageWindows.some(function (ctor) { return win instanceof ctor; }) &&
                text === message._texts.join("\n")) {
                return display.message(text, located(TEXT));
            }
            return text;
        };

        var choice = null;
        var ChoiceWindow = global.Window_ChoiceList;
        if (ChoiceWindow && ChoiceWindow.prototype) {
            var proto = ChoiceWindow.prototype;
            function wrapChoice(key, drawing) {
                var method = proto[key];
                if (typeof method !== "function") { return; }
                proto[key] = function (index) {
                    var previous = choice;
                    try {
                        var message = global.$gameMessage;
                        var raw = message && message._choices;
                        if (Array.isArray(raw) && raw.length) {
                            choice = { win: this, raw: raw, shown: display.choices(raw, located(CHOICES)),
                                       index: drawing ? index : -1, next: 0 };
                        }
                    } catch (e) { state.reportError("choice label swap", e); }
                    try { return method.apply(this, arguments); }
                    finally { choice = previous; }
                };
            }
            wrapChoice("drawItem", true);
            wrapChoice("maxChoiceWidth", false);
            // MV measures each choice with textWidthEx, MZ with textSizeEx.
            // Keep the active position through any nested conversion in that
            // measurement, including identical source choices with different answers.
            ["textWidthEx", "textSizeEx"].forEach(function (key) {
                var measure = proto[key];
                if (typeof measure !== "function") { return; }
                proto[key] = function (text) {
                    var current = choice;
                    if (!current || current.win !== this || current.index !== -1 ||
                        current.raw[current.next] !== text) { return measure.apply(this, arguments); }
                    current.index = current.next++;
                    try { return measure.apply(this, arguments); }
                    finally { current.index = -1; }
                };
            });
        }

        state.before = function (text) {
            if (choice && choice.win === this && choice.raw[choice.index] === text) {
                return choice.shown[choice.index];
            }
            // MV creates the message's layout at conversion. MZ also swaps
            // before creating a text state, where the engine checks direction.
            return display.display(state.messageText(this, text));
        };
    }

    // ---- Startup ----

    /**
     * Draw-time: read a file under the game's data folder as the game has
     * it, by its translation-file key (`data/...`), decoded with `charset`.
     */
    function dataReader(fs, root) {
        var path = require("path");
        var bases = [];
        try {
            var page = decodeURIComponent(scope.location.pathname);
            if (/^\/[A-Za-z]:/.test(page)) { page = page.slice(1); }
            bases.push(path.dirname(page));
        } catch (e) { /* Not a page loaded from a file. */ }
        if (root) { bases.push(path.join(root, "www"), root); }
        return function (key, charset) {
            for (var i = 0; i < bases.length; i++) {
                var bytes;
                try { bytes = fs.readFileSync(path.join(bases[i], key)); } catch (e) { continue; }
                if (charset && charset !== "utf-8") {
                    var text = decodeBytes(new Uint8Array(bytes), charset);
                    if (text !== null) { return text; }
                }
                return bytes.toString("utf8");
            }
            return null;
        };
    }

    /** This script's plugin name, when the engine loaded it with a script tag. */
    function ownName() {
        try {
            var src = typeof document !== "undefined" && document.currentScript && document.currentScript.src;
            var match = src && /([^\/\\]+)\.js(?:[?#].*)?$/.exec(src);
            return match ? decodeURIComponent(match[1]) : null;
        } catch (e) { return null; }
    }

    function start() {
        // First in the list: Bitmap.prototype.drawText is replaced before the game's plugins load.
        try { rpgmrtDrawTextHooks(scope.Bitmap); } catch (e) { /* The engine has no Bitmap yet. */ }
        var manager = scope.PluginManager;
        function params(name) {
            return (manager && typeof manager.parameters === "function") ? (manager.parameters(name) || {}) : {};
        }
        // Installed twice: first in the list for the parameters and file
        // hooks, after text fit for the data and draw hooks. A list with
        // only the later entry gets everything there.
        var own = ownName();
        var early = params(EARLY_NAME);
        var isEarly = own ? own === EARLY_NAME : !!early.file;
        var raw = isEarly ? early : params(PLUGIN_NAME);
        var fs = nodeFs();
        var root = fs ? copyRoot(fs) : null;
        var log = makeLog(fs, root);
        if (!fs) {
            log({ kind: "error", message: "the translation file needs NW.js file access" });
            return null;
        }
        var started = now();
        var translation = readTranslation(fs, candidates(raw.file, raw.name, root), log);
        if (!translation) { return null; }
        var ranges = [];
        try { ranges = JSON.parse(raw.ranges || "[]"); } catch (e) { ranges = []; }
        var drawTime = raw.mode === "draw_time";
        var state = installEarly(scope, translation, ranges, log, {
            fs: fs, drawTime: drawTime, read: drawTime ? dataReader(fs, root) : null
        });
        // Live answers: watched once text fit, which takes the drawn rows,
        // has loaded, so from the later entry.
        var late = function () {
            state.late();
            state.poll = watch(scope, fs, translation.__path, state, translation, log, 500);
        };
        if (isEarly) {
            api.late = function () { api.late = null; late(); };
        } else {
            late();
        }
        log({ kind: "loaded", ms: Math.round((now() - started) * 1000) / 1000,
              files: Object.keys(translation.files).length,
              labels: Object.keys(translation.labels || {}).length,
              mode: drawTime ? "draw_time" : "load_time" });
        return state;
    }

    var api = {
        canonical: canonical, wasHash: wasHash, applyOps: applyOps,
        applyParameters: applyParameters, applyTextOps: applyTextOps, applyByteOps: applyByteOps,
        makeSwapper: makeSwapper, install: install, installEarly: installEarly, dataKey: dataKey,
        unitsOf: unitsOf, literalsOf: literalsOf,
        watch: watch, makeLog: makeLog, started: true, active: null, late: null
    };
    if (!scope.__rpgmrtLoadTimeTest) {
        try { api.active = start(); }
        catch (e) { console.warn(PLUGIN_NAME + ": disabled (" + (e && e.message) + ")"); }
    }
    return api;
})();
if (typeof module !== "undefined" && module.exports) { module.exports = RPGMrtLoadTime; }
