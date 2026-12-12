// RPGMrt boot guard v6. Installed first in the MV/MZ plugin list.
// Bitmap.prototype.drawText is shared by every RPGMrt script and replaced
// here, before the game's plugins load (see rpgmrtDrawTextHooks).
(function () {
    "use strict";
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
    try { if (typeof Bitmap !== "undefined") { rpgmrtDrawTextHooks(Bitmap); } } catch (e) { /* No Bitmap here. */ }
})();
(function () {
    "use strict";
    try {
        if (typeof require !== "function" || typeof process === "undefined") return;
        var fs = require("fs");
        var path = require("path");
        var root = process.cwd();
        while (!fs.existsSync(path.join(root, ".rpgmrt-source"))) {
            var parent = path.dirname(root);
            if (parent === root) return;
            root = parent;
        }
        var file = path.join(root, "rpgmrt-game-errors.jsonl");
        var run = process.env.RPGMRT_BOOT_RUN || "";
        var booted = false;
        var requests = new WeakMap();
        var seen = Object.create(null);
        var reportFailure = console.error.bind(console);

        function singleLine(value) {
            return typeof value === "string" ? value.split(/[\r\n?#]/)[0].slice(0, 768) : "";
        }

        function append(entry) {
            try {
                if (fs.existsSync(file) && !fs.lstatSync(file).isFile()) return false;
                entry.v = 1;
                entry.run = run;
                if (!entry.at) entry.at = new Date().toISOString();
                fs.appendFileSync(file, JSON.stringify(entry) + "\n");
                return true;
            } catch (error) {
                // Reporting failures must never replace the engine's error.
                reportFailure("RPGMrt could not write its game error log", error);
                return false;
            }
        }

        function record(kind, message, url) {
            var detail = singleLine(message);
            var resource = singleLine(url);
            var key = JSON.stringify([kind, detail, resource]);
            if (!seen[key]) seen[key] = append({kind: kind, message: detail, path: resource});
        }

        function caller(stack) {
            if (typeof stack !== "string") return "";
            for (var line of stack.split("\n").slice(1)) {
                var frame = /(?:^|[\/\\(\s])(js[\/\\][^\r\n]+?\.js):\d+(?::\d+)?\)?\s*$/i.exec(line);
                if (frame) {
                    var file = frame[1].replace(/\\/g, "/");
                    if (file !== "js/plugins/RPGMrtBootGuard.js") return file;
                }
            }
            return "";
        }

        function messageText(value) {
            // Leave object coercion to the dialog or console. Calling a plugin's
            // toString twice could change state or throw before the original call.
            switch (typeof value) {
            case "string": return value;
            case "undefined": return "undefined";
            case "number":
            case "boolean":
            case "bigint":
            case "symbol": return String(value);
            case "function": return "[function]";
            default: return value === null ? "null" : "[object]";
            }
        }

        function notice(kind, message, file) {
            var scene = SceneManager._scene;
            return {
                kind: kind, message: message, path: file,
                scene: scene && scene.constructor ? scene.constructor.name : "",
                at: new Date().toISOString()
            };
        }

        function inspect(fn) {
            try {
                return fn();
            } catch (error) {
                reportFailure("RPGMrt could not inspect a game event", error);
            }
        }

        // Under Proton, Wine draws a Windows caption on the game window, so a
        // windowed gamescope launch shows it above a clipped game. RPGMrt sets
        // this flag only for those launches; fullscreen drops the caption.
        // The engine resizes its window during boot, which leaves fullscreen,
        // so fullscreen is restored after any resize that left it windowed.
        if (process.env.RPGMRT_GAMESCOPE_FILL === "1") {
            inspect(function () {
                if (typeof nw === "undefined" || !nw.Window || typeof nw.Window.get !== "function") return;
                var gameWindow = nw.Window.get();
                var pending = null;
                var fill = function () {
                    pending = null;
                    inspect(function () {
                        if (!gameWindow.isFullscreen) gameWindow.enterFullscreen();
                    });
                };
                gameWindow.on("resize", function () {
                    if (pending === null) pending = setTimeout(fill, 250);
                });
                fill();
            });
        }

        function observeDialogs(owner) {
            ["alert", "confirm", "prompt"].forEach(function (kind) {
                var original = owner[kind];
                if (typeof original !== "function") return;
                owner[kind] = function () {
                    var args = arguments;
                    var entry = inspect(function () {
                        return notice(kind, args.length ? messageText(args[0]) : "", caller(new Error().stack));
                    });
                    // Log before opening a modal dialog so Play can see it while
                    // the game is blocked. Link its dismissal and any answer.
                    if (entry) entry.dialog = dialogPrefix + (++dialog);
                    var written = entry && append(entry);
                    var answer = original.apply(this, arguments);
                    if (written) {
                        var closed = {kind: "dialog_closed", dialog: entry.dialog};
                        if ((kind === "confirm" && typeof answer === "boolean") ||
                            (kind === "prompt" && (answer === null || typeof answer === "string"))) {
                            closed.answer = answer;
                        }
                        append(closed);
                    }
                    return answer;
                };
            });
        }

        function observeConsole() {
            var counts = Object.create(null);
            ["error", "warn"].forEach(function (level) {
                observe(console, level, function () {
                    var file = caller(new Error().stack);
                    if (level === "warn" && (!file ||
                        /^js\/plugins\/(?:RPGMrtBootGuard|RPGMrtObserve|TranslatorTextFit)\.js$/i.test(file))) return;
                    var message = Array.prototype.map.call(arguments, function (arg) {
                        if (arg instanceof Error) {
                            var detail = Object.getOwnPropertyDescriptor(arg, "message");
                            if (detail && typeof detail.value === "string") return detail.value;
                        }
                        return messageText(arg);
                    }).join(" ");
                    var kind = "console_" + level;
                    var key = JSON.stringify([kind, message]);
                    var count = counts[key] || 0;
                    if (count >= 3) return;
                    var entry = notice(kind, message, file);
                    entry.repeat = count + 1;
                    if (append(entry)) counts[key] = count + 1;
                });
            });
        }

        function observeNativePrompts() {
            observeDialogs(window);
            // NW.js exposes its DOM dialog methods through Window.window.
            // In the usual single-window game this is the same browser window.
            inspect(function () {
                if (typeof nw !== "undefined" && nw.Window && typeof nw.Window.get === "function") {
                    var browser = nw.Window.get().window;
                    if (browser && browser !== window) observeDialogs(browser);
                }
            });
            window.addEventListener("beforeunload", function (event) {
                // Run after the game's handlers, including property handlers
                // assigned after this first plugin loaded.
                window.addEventListener("beforeunload", function tail(current) {
                    window.removeEventListener("beforeunload", tail);
                    inspect(function () {
                        if (current !== event) return;
                        var message = typeof current.returnValue === "string" ? current.returnValue : "";
                        if (message || current.defaultPrevented) {
                            append(notice("beforeunload", message, ""));
                        }
                    });
                });
            }, true);
            // On older NW.js, adding an uncaughtException listener would
            // suppress Node's default crash. Observing emit preserves its result.
            observe(process, "emit", function (name, error) {
                if (name !== "uncaughtException") return;
                var message = error && typeof error.message === "string" ? error.message : messageText(error);
                append(notice("node_exception", message, caller(error && error.stack)));
            });
        }

        window.__rpgmrtLiveTableError = function () {
            record("error", "Live translations could not be read", "rpgmrt-live.jsonl");
        };

        function observe(object, name, before) {
            if (!object || typeof object[name] !== "function") return;
            var original = object[name];
            object[name] = function () {
                try {
                    before.apply(this, arguments);
                } catch (error) {
                    reportFailure("RPGMrt could not inspect a game event", error);
                }
                return original.apply(this, arguments);
            };
        }

        function errorKind(error, fallback, url) {
            if (Array.isArray(error) && error[0] === "LoadError") {
                record("resource", "Could not load resource", error[1]);
            } else {
                // Exception messages can embed an entire JSON payload or dialogue.
                var type = error && error.name;
                var message = error && error.message;
                var known = /^(?:Unexpected token|Cannot read propert(?:y|ies)|Cannot set propert(?:y|ies)|Invalid or unexpected token|Failed to execute|Unterminated string|Invalid regular expression|Cannot assign to read only property|Maximum call stack size exceeded)\b/.exec(
                    typeof message === "string" ? message : ""
                );
                var stack = error && error.stack;
                // Promise rejections have no event filename. Accept the
                // relative frames used by script loaders and portable patch names.
                var frame = typeof stack === "string" && (
                    /(?:^|[\/\\(\s])(js\/plugins\/RPGMrtLocal_[^\/\\:\r\n]+\.js:\d+(?::\d+)?)/m.exec(stack) ||
                    /(?:^|[\/\\])((?:js|data)\/[\w%./@+-]+\.(?:js|json):\d+(?::\d+)?)/m.exec(stack));
                record("error", (/^(Error|TypeError|SyntaxError|RangeError|ReferenceError|URIError|EvalError)$/.test(type)
                    ? type + ": " + fallback : fallback) + (known ? " (" + known[0] + ")" : ""),
                    url || (frame && frame[1]));
            }
        }

        window.addEventListener("error", function (event) {
            inspect(function () {
                var target = event.target;
                if (target && target !== window && (target.src || target.href)) {
                    // The engine's plugin loader marks its scripts with _url and
                    // reports their failure itself. Another script a plugin adds
                    // is optional to the game: code that needed it fails visibly.
                    var optional = target.tagName === "SCRIPT" && !target._url;
                    record(optional ? "resource-optional" : "resource",
                        optional ? "Optional script failed to load" : "Browser resource failed to load",
                        target.src || target.href);
                } else {
                    errorKind(event.error, "Uncaught script error", event.filename);
                }
            });
        }, true);
        window.addEventListener("unhandledrejection", function (event) {
            inspect(function () { errorKind(event.reason, "Unhandled promise rejection"); });
        });

        observe(SceneManager, "catchException", function (error) {
            errorKind(error, "Engine exception");
        });
        observe(SceneManager, "onError", function (event) {
            errorKind(event && event.error, "Engine script error", event && event.filename);
        });
        observe(SceneManager, "catchNormalError", function (error) {
            errorKind(error, "Engine exception");
        });
        observe(SceneManager, "catchLoadError", function (error) {
            errorKind(error, "Engine load error");
        });
        function observeErrorScreen() {
            var texts;
            try {
                var localization = path.join(root, "rpgmrt-diagnostic-text.json");
                if (fs.existsSync(localization)) {
                    var info = fs.lstatSync(localization);
                    if (info.isFile() && info.size <= 8192) texts = JSON.parse(fs.readFileSync(localization, "utf8"));
                }
                // Unversioned files are version 1; a newer one keeps the stock page.
                if (texts && texts.$version !== undefined && texts.$version !== 1) texts = null;
            } catch (error) { /* An invalid translation file leaves stock UI intact. */ }
            function rendition(key) {
                var answer = texts && texts[key];
                return typeof answer === "string" && answer.trim() ? answer : null;
            }
            function localize(printer, resource, separatePath, retryOnly) {
                if (!texts || !printer) return;
                var heading = rendition("Loading Error");
                var retry = rendition("Retry");
                var template = rendition("Failed to load: %1");
                var prefix = "Failed to load: ";
                if (template && template.split("%1").length !== 2) template = null;
                function message(asset) {
                    return template.replace("%1", function () { return asset; });
                }
                function visit(node) {
                    if (!retryOnly && template && typeof resource === "string" &&
                        ((separatePath && node.id === "errorMessage") ||
                        (node.nodeName === "FONT" && node.firstChild && node.firstChild.nodeType === 3 &&
                            node.firstChild.data.indexOf(prefix) === 0))) {
                        // MV constructs the stock message with HTML. Replace all of its
                        // children so entity-like or markup-like path bytes remain text.
                        node.textContent = message(resource);
                        return;
                    }
                    if (node.nodeType === 3) {
                        var value = node.data;
                        if (!retryOnly && heading && (value === "Loading Error" ||
                            (separatePath && value === "Failed to load"))) node.data = heading;
                        else if (retry && value === "Retry" && node.parentNode &&
                            node.parentNode.nodeName === "BUTTON") node.data = retry;
                        else if (!retryOnly && template && value.indexOf(prefix) === 0) {
                            node.data = message(typeof resource === "string" ? resource : value.slice(prefix.length));
                        }
                        return;
                    }
                    for (var child = node.firstChild; child; child = child.nextSibling) visit(child);
                }
                visit(printer);
            }
            function screen(name, message) {
                var text = typeof message === "string" ? message : messageText(message);
                var heading = typeof name === "string" ? name : "";
                var entry = notice("engine_error", heading ? heading + "\n" + text : text, caller(new Error().stack));
                var key = JSON.stringify([entry.kind, entry.message, entry.path]);
                if (!seen[key]) seen[key] = append(entry);
            }
            var printing = 0;
            var original = Graphics.printError;
            if (typeof original === "function") {
                Graphics.printError = function (name, message) {
                    inspect(function () { screen(name, message); });
                    printing++;
                    try {
                        var result = original.apply(this, arguments);
                        var owner = this;
                        inspect(function () {
                            var separate = name === "Failed to load";
                            var prefix = "Failed to load: ";
                            var resource = separate ? message :
                                (typeof message === "string" && message.indexOf(prefix) === 0 ? message.slice(prefix.length) : undefined);
                            localize(owner._errorPrinter, resource, separate);
                        });
                        return result;
                    } finally {
                        printing--;
                    }
                };
            }
            if (texts) ["printLoadingError", "showRetryButton"].forEach(function (method) {
                var draw = Graphics[method];
                if (typeof draw !== "function") return;
                Graphics[method] = function (value) {
                    var result = draw.apply(this, arguments);
                    var owner = this;
                    inspect(function () {
                        localize(owner._errorPrinter, method === "printLoadingError" ? value : undefined,
                            false, method === "showRetryButton");
                    });
                    return result;
                };
            });
            observe(Graphics, "_makeErrorHtml", function (name, message) {
                // MZ builds and clears the error container with empty markup.
                if (!printing && (name || message)) screen(name, message);
            });
        }

        var dialog = 0;
        var dialogPrefix = process.pid + "-" + process.hrtime().join("-") + "-";
        inspect(observeNativePrompts);
        inspect(observeConsole);
        observeErrorScreen();

        observe(Graphics, "printLoadingError", function (url) {
            record("resource", "Could not load resource", url);
        });
        if (typeof ResourceHandler !== "undefined") {
            var createLoader = ResourceHandler.createLoader;
            ResourceHandler.createLoader = function (url) {
                var retry = createLoader.apply(this, arguments);
                return function () {
                    if (url) record("resource", "Resource request failed", url);
                    return retry.apply(this, arguments);
                };
            };
        }
        window.addEventListener("rpgmrt-fallback-font-loaded", function () {
            record("font", "Optional fallback font loaded", "RPGMrtFallback");
        });
        var fontUrls = Object.create(null);
        observe(Graphics, "loadFont", function (family, url) {
            fontUrls[family] = url;
        });
        if (document.fonts && document.fonts.addEventListener) {
            document.fonts.addEventListener("loadingerror", function (event) {
                for (var i = 0; i < event.fontfaces.length; i++) {
                    var family = event.fontfaces[i].family;
                    var name = String(family).replace(/^["']|["']$/g, "");
                    // MV waits only for GameFont and draws any other family
                    // with a system font; MZ reports its fonts through
                    // FontManager. Another family's failure is not an error.
                    var required = name === "GameFont" || (typeof FontManager !== "undefined" &&
                        FontManager._urls && Object.prototype.hasOwnProperty.call(FontManager._urls, name));
                    record(required ? "resource" : "font",
                        required ? "Font failed to load" : "Optional font failed to load",
                        fontUrls[family] || fontUrls[name] || family);
                }
            });
        }

        function observeDecrypt(owner) {
            if (!owner || typeof owner.decryptArrayBuffer !== "function") return;
            var decrypt = owner.decryptArrayBuffer;
            owner.decryptArrayBuffer = function () {
                try {
                    return decrypt.apply(this, arguments);
                } catch (error) {
                    record("resource", "Encrypted asset could not be decoded");
                    throw error;
                }
            };
        }
        observeDecrypt(typeof Utils === "undefined" ? null : Utils);
        observeDecrypt(typeof Decrypter === "undefined" ? null : Decrypter);

        observe(Bitmap.prototype, "_onError", function () {
            record("resource", "Image failed to load", this._url || this.url);
        });
        if (typeof ImageManager !== "undefined") {
            observe(ImageManager, "throwLoadError", function (bitmap) {
                record("resource", "Image failed to load", bitmap._url || bitmap.url);
            });
        }
        observe(WebAudio.prototype, "_onError", function () {
            record("resource", "Audio failed to load", this._url || this.url);
        });
        if (typeof Html5Audio !== "undefined") {
            observe(Html5Audio, "_onError", function () {
                record("resource", "Audio failed to load", this._url || this.url);
            });
        }
        if (typeof FontManager !== "undefined") {
            observe(FontManager, "throwLoadError", function (family) {
                record("resource", "Font failed to load", this._urls[family]);
            });
        }
        observe(DataManager, "onLoad", function (data) {
            if (data && typeof $dataSystem !== "undefined" && data === $dataSystem &&
                (data.hasEncryptedImages || data.hasEncryptedAudio) &&
                !/^[0-9a-f]{32}$/i.test(data.encryptionKey)) {
                record("resource", "Invalid asset encryption key", "data/System.json");
            }
        });

        observe(DataManager, "onXhrError", function (_, src, url) {
            record("resource", "Game data failed to load", url || src);
        });
        // MV parses JSON inside the XHR callback with no DataManager hook.
        // Stock loaders also use XHR for encrypted images, sounds and effects.
        if (typeof XMLHttpRequest !== "undefined") {
            observe(XMLHttpRequest.prototype, "open", function (_, url) {
                requests.delete(this);
                var folder = typeof url === "string" && /(?:^|\/)(data|img|audio|fonts|effects)\//i.exec(url);
                if (!folder) return;
                var kind = folder[1].toLowerCase();
                if (kind === "data" && !/\.json(?:[?#]|$)/i.test(url)) return;
                var labels = {data: "Game data", img: "Image", audio: "Audio",
                    fonts: "Font", effects: "Effect"};
                requests.set(this, {url: url, kind: kind, label: labels[kind]});
            });
            var send = XMLHttpRequest.prototype.send;
            XMLHttpRequest.prototype.send = function () {
                var request = this;
                var asset = requests.get(request);
                if (asset) {
                    request.addEventListener("error", function () {
                        record("resource", asset.label + " failed to load", asset.url);
                    }, {once: true});
                    request.addEventListener("load", function () {
                        if (request.status >= 400) {
                            record("resource", asset.label + " failed to load", asset.url);
                        }
                    }, {once: true});
                    var onload = request.onload;
                    if (asset.kind === "data" && typeof onload === "function") {
                        request.onload = function () {
                            try {
                                return onload.apply(this, arguments);
                            } catch (error) {
                                if (error instanceof SyntaxError) {
                                    record("resource", "Game data could not be parsed", asset.url);
                                }
                                throw error;
                            }
                        };
                    }
                }
                return send.apply(this, arguments);
            };
        }

        function sceneStarted() {
            var scene = SceneManager._scene;
            if (booted || !scene || !(scene instanceof Scene_Base)) return;
            var name = scene.constructor.name;
            if (scene instanceof Scene_Boot || name === "Scene_Splash") return;
            booted = true;
            record("boot", "Started " + name);
        }

        // Check mode drives the normal title and map entry points. Updating
        // after a scene has started lets plugins finish replacing those methods.
        function checkMenu() {
            var state = "map";
            var startedNewGame = false;
            var mapClass;
            var menuClass;
            var waitUntil;
            var mapSince;
            var commands = [];

            function ready() {
                var scene = SceneManager._scene;
                if (!(scene instanceof Scene_Base) || SceneManager.isSceneChanging()) return null;
                // MV 1.6.1 tracks Scene_Base.start on SceneManager, while
                // MZ tracks it on the scene itself.
                var started = typeof scene.isStarted === "function" ? scene.isStarted() :
                    SceneManager.isCurrentSceneStarted();
                return started && scene;
            }

            // An enabled command can open a scene, select a party member,
            // run a common event or perform an action. Only run callbacks
            // whose whole body is a direct scene push, even for custom symbols.
            function directCommands(scene) {
                var window = scene._commandWindow;
                if (!window || !Array.isArray(window._list) || !window._handlers) return [];
                return window._list.filter(function (command) {
                    if (!command.enabled) return false;
                    var handler = window._handlers[command.symbol];
                    if (typeof handler !== "function") return false;
                    var bound = /^bound ([\w$]+)$/.exec(handler.name);
                    if (bound) handler = scene[bound[1]];
                    return typeof handler === "function" &&
                        /^(?:[^{}=>]*\([^()]*\)\s*(?:=>\s*)?|\w+\s*=>\s*)\{\s*(?:return\s+)?SceneManager\s*\.\s*push\s*\(\s*[\w$.]+\s*\)\s*;?\s*\}$/.test(
                            Function.prototype.toString.call(handler)
                        );
                }).map(function (command) { return command.symbol; });
            }

            function update() {
                var scene = ready();
                if (!scene) return;
                sceneStarted();
                if (state === "map") {
                    if (!startedNewGame && typeof Scene_Title !== "undefined" && scene instanceof Scene_Title &&
                        typeof scene.commandNewGame === "function") {
                        startedNewGame = true;
                        record("menu-check", "Starting a new game");
                        scene.commandNewGame();
                        return;
                    }
                    if (typeof Scene_Map === "undefined" || !(scene instanceof Scene_Map) ||
                        typeof scene.callMenu !== "function") return;
                    // Let the map run its first event commands, which may
                    // turn the main menu off before a player could open it.
                    if (mapSince === undefined) mapSince = Date.now();
                    if (Date.now() < mapSince + 1000) return;
                    if (typeof $gameSystem !== "undefined" && $gameSystem &&
                        typeof $gameSystem.isMenuEnabled === "function" && !$gameSystem.isMenuEnabled()) {
                        // A player cannot open it either: the scene check ends here.
                        record("menu-off", "The game has the main menu turned off");
                        clearInterval(timer);
                        return;
                    }
                    // The map has finished starting. A pending intro message
                    // can keep canMove false indefinitely in a headless check.
                    record("menu-check", "Opening the main menu");
                    mapClass = scene.constructor;
                    state = "opening";
                    waitUntil = Date.now() + 2000;
                    scene.callMenu();
                } else if (state === "opening") {
                    if (scene instanceof mapClass) {
                        // Some map menu hooks apply normal input conditions
                        // even when the check calls them directly.
                        if (Date.now() >= waitUntil && typeof Scene_Menu === "function") {
                            waitUntil = Infinity;
                            record("menu-check", "Using the engine menu scene");
                            SceneManager.push(Scene_Menu);
                        }
                        return;
                    }
                    menuClass = scene.constructor;
                    record("menu", "Main menu opened");
                    waitUntil = Date.now() + 2000;
                    state = "menu";
                    commands = directCommands(scene);
                } else if (state === "menu" && scene instanceof menuClass && Date.now() >= waitUntil) {
                    if (!commands.length) {
                        state = "returning";
                        SceneManager.pop();
                        return;
                    }
                    var symbol = commands.shift();
                    var window = scene._commandWindow;
                    var index = window._list.findIndex(function (command) {
                        return command.symbol === symbol && command.enabled;
                    });
                    if (index === -1) throw new Error("Menu commands changed during boot check");
                    window.select(index);
                    state = "command";
                    window.callHandler(symbol);
                } else if (state === "command" && !(scene instanceof menuClass)) {
                    record("menu-command", "Started " + scene.constructor.name);
                    waitUntil = Date.now() + 250;
                    state = "closing-command";
                } else if (state === "closing-command" && Date.now() >= waitUntil) {
                    state = "menu";
                    SceneManager.pop();
                } else if (state === "returning" && scene instanceof mapClass) {
                    record("menu-complete", "Returned from main menu");
                    clearInterval(timer);
                }
            }

            var timer = setInterval(function () {
                try {
                    update();
                } catch (error) {
                    clearInterval(timer);
                    errorKind(error, "Menu check failed");
                }
            }, 100);
        }

        // Both engines call onSceneStart only after scene.start has returned.
        observe(SceneManager, "onSceneStart", sceneStarted);
        record("guard", "Boot diagnostics ready");
        if (process.env.RPGMRT_BOOT_CHECK === "1") {
            // A new game or transfer can trigger an autosave. A diagnostic
            // launched on an existing copy must keep its player's slots.
            if (typeof StorageManager !== "undefined") {
                if (typeof StorageManager.saveObject === "function") {
                    StorageManager.saveObject = function () { return Promise.resolve(); };
                }
                if (typeof StorageManager.save === "function") {
                    StorageManager.save = function () {};
                }
            }
            checkMenu();
        }
    } catch (error) {
        console.error("RPGMrt could not install its boot guard", error);
    }
}());
