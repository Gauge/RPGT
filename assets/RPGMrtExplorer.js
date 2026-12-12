// RPGMrt internal MV/MZ content explorer v3.
(function () {
    "use strict";

    // Early MV bundles can run on Chromium builds without Array.find or
    // Object.assign. Keep these helpers local to the internal driver.
    function first(items, matches) {
        for (var i = 0; i < items.length; i++) {
            if (matches(items[i])) return items[i];
        }
    }

    function contextCopy(fields) {
        var copy = {};
        Object.keys(fields).forEach(function (key) { copy[key] = fields[key]; });
        return copy;
    }

    // `makeController` (diagnostics play mode, RPGMrtPlayer.js) replaces the
    // content sweep while its play budget lasts; without it this is the sweep.
    function driver(config, record, clock, makeController) {
        var started = clock();
        var hold = 220; // Give the monitor a complete message page or scene before advancing.
        var idle = config.stallMs;
        config.titleHoldMs = config.titleHoldMs || 9000;
        config.titleMapMs = config.titleMapMs || 15000;
        config.frameCommands = config.frameCommands || 20000;
        var seed = config.seed >>> 0;
        var operation = null;
        var phase = "title";
        var phaseAt = started;
        var ended = false;
        var titleAttempted = false;
        var mapIds = [];
        var allMapIds = [];
        var commonIds = [];
        var mapIndex = 0;
        var commonIndex = 0;
        var sweep = null;
        var menuTasks = [];
        var lastMap = 0;
        var battle = null;
        var lastInput = started;
        var pauses = new WeakMap();
        var inaccessibleMaps = new Set();
        var reloadedMaps = new Set();
        var retriedAuthoredMaps = new Set();
        var recoveryMap = 0;
        var recoveryDeadline = 0;
        var frameAt = started;
        var rendererStalled = false;
        var menuTotal = 0;
        var mapsSwept = 0;
        var lastProgress = "";
        var resume = config.resume || null;
        var titleSceneAt = 0;
        var titleDirect = false;
        var frameToken = 0;
        var frameCommands = new WeakMap();
        var neverWaits = new Set();
        // Later passes: a map whose sweep the map budget cut short
        // resumes at its next event, and a map authored work blocked gets
        // one more visit, while the run budget lasts.
        var pass = 1;
        var maxPasses = 4;
        var deferred = [];
        var deferredEvents = {};
        var completedMaps = new Set();
        var authoredBlocked = new Set();
        var authoredRetried = new Set();
        var beatAt = started;
        var controller = null;

        function progress(stage, done, total) {
            if (!config.diagnostic) return;
            var key = [stage, done, total].join(":");
            if (key === lastProgress) return;
            lastProgress = key;
            record("explore-progress", stage, { done: done, total: total });
        }

        function draw() {
            if (typeof RPGMrtObserve !== "undefined" && RPGMrtObserve) RPGMrtObserve.flush(true);
        }

        function ready() {
            var scene = SceneManager._scene;
            if (!scene || SceneManager.isSceneChanging()) return null;
            // MV 1.6 tracks start on SceneManager, MZ tracks it on Scene_Base.
            var started = typeof scene.isStarted === "function" ? scene.isStarted() :
                SceneManager.isCurrentSceneStarted();
            return started ? scene : null;
        }

        function engineClass(name) {
            return typeof window !== "undefined" ? window[name] : null;
        }

        function finish(reason) {
            if (ended) return;
            draw();
            ended = true;
            record("explore-end", reason, { elapsed_ms: clock() - started });
        }

        function defer(map, events, authored) {
            if (!map || completedMaps.has(map) || (authored && authoredRetried.has(map))) return;
            // A sweep whose last event was running has nothing left to resume.
            if (events && !events.length) return;
            if (deferred.indexOf(map) === -1) deferred.push(map);
            if (events && events.length) deferredEvents[map] = events.slice();
            else if (!authored) delete deferredEvents[map];
            if (authored) authoredBlocked.add(map);
        }

        function passMaps() {
            return pass >= maxPasses ? [] : deferred.filter(function (id) {
                return !inaccessibleMaps.has(id) || authoredBlocked.has(id);
            });
        }

        function nextPass() {
            var maps = passMaps();
            deferred = [];
            if (!maps.length) return false;
            pass++;
            maps.forEach(function (id) {
                if (!authoredBlocked.has(id)) return;
                authoredBlocked.delete(id);
                authoredRetried.add(id);
                inaccessibleMaps.delete(id);
                retriedAuthoredMaps.delete(id);
            });
            mapIds = maps;
            mapIndex = 0;
            record("explore-pass", "Sweep pass started", { pass: pass, maps: maps.length });
            return true;
        }

        function changePhase(next) {
            phase = next;
            phaseAt = clock();
        }

        function begin(kind, limit, fields) {
            var now = clock();
            operation = {
                kind: kind, at: now, deadline: now + limit, progressAt: now,
                steps: 0, positions: new Set(), fields: fields, reached: false
            };
            return operation;
        }

        function issue(reason, error) {
            var fields = operation ? contextCopy(operation.fields) : { phase: phase };
            fields.operation = operation ? operation.kind : phase;
            if (error) fields.stack = String(error.stack || error).slice(0, 4096);
            record("explore-error", reason, fields);
        }

        function clearMapWork() {
            if ($gameMap && $gameMap._interpreter) $gameMap._interpreter.clear();
            if ($gameMap) $gameMap.events().forEach(function (event) {
                event.clearStartingFlag();
                if (event.unlock) event.unlock();
                // Parallel pages own an interpreter separate from the map's.
                if (event._interpreter) event._interpreter.clear();
            });
            if ($gameMessage) $gameMessage.clear();
            if ($gameTemp && $gameTemp.clearCommonEventReservation) {
                $gameTemp.clearCommonEventReservation();
            } else if ($gameTemp && $gameTemp.retrieveCommonEvent) {
                // MZ 1.3 uses a FIFO; MV 1.6 uses one reserved id.
                while ($gameTemp.isCommonEventReserved()) $gameTemp.retrieveCommonEvent();
            }
            if ($gamePlayer && $gamePlayer.isTransferring()) $gamePlayer.clearTransferInfo();
        }

        function loadingTransfer(scene) {
            return scene instanceof Scene_Map && scene._transfer && scene._mapLoaded === false &&
                !SceneManager.isSceneChanging();
        }

        // Scene_Map.stop (MV and MZ) closes windows that onMapLoaded creates,
        // so SceneManager.goto from a map scene whose map has not loaded yet
        // throws in the game's own code. That scene can be waiting on its own
        // map (no transfer) as well as on a transfer.
        function unloadedMap(scene) {
            return scene instanceof Scene_Map && scene._mapLoaded === false;
        }

        // Go to a fresh map scene, or, while the current one is still
        // loading, load the reserved transfer into it. Without a reserved
        // transfer it is left to finish loading its own map.
        function gotoMap(target) {
            var scene = SceneManager._scene;
            if (!unloadedMap(scene)) {
                SceneManager.goto(Scene_Map);
                return;
            }
            var map = target || ($gamePlayer.isTransferring() && $gamePlayer.newMapId && $gamePlayer.newMapId());
            if (map && typeof DataManager !== "undefined" && DataManager.loadMapData) {
                // onMapLoaded performs the transfer only on a transfer scene.
                scene._transfer = true;
                DataManager.loadMapData(map);
            }
        }

        function recover(reason, scene, error) {
            // An event or common event can start its own transfer before an
            // operation times out. The active scene can still be loading.
            if (phase !== "title" && loadingTransfer(SceneManager._scene)) {
                skipBrokenMap(error || new Error(reason));
                return;
            }
            issue(reason, error);
            var failed = operation;
            operation = null;
            if (phase === "title") {
                finish("title-failed");
                return;
            }
            if (failed && failed.kind === "transfer") sweep = null;
            clearMapWork();
            if (!(scene instanceof Scene_Map) || SceneManager.isSceneChanging()) {
                SceneManager.clearStack();
                gotoMap();
            }
        }

        function recoverAuthored(reason, scene, map) {
            // An autorun or a scene opened by game code can re-enter as soon
            // as recovery restores the map. Advance after one failed retry.
            if (retriedAuthoredMaps.has(map)) {
                skipBrokenMap(null, true);
                return;
            }
            retriedAuthoredMaps.add(map);
            recover(reason, scene);
        }

        function recoverOperation(reason, scene) {
            if (operation.kind === "authored") recoverAuthored(reason, scene, operation.fields.map);
            else recover(reason, scene);
        }

        function skipBrokenMap(error, authored) {
            // Asset errors can also stop a menu before its scene is ready.
            // Leaving that menu enabled would retry it on every recovery map.
            var scene = SceneManager._scene;
            if (phase === "menus" && !(scene instanceof Scene_Map)) {
                if (typeof ImageManager !== "undefined" && ImageManager.clear) ImageManager.clear();
                recover("Engine resource stopped the menu", scene, error);
                menuTasks.length = 0;
                changePhase("content");
                return;
            }
            var pending = $gamePlayer.isTransferring() && $gamePlayer.newMapId && $gamePlayer.newMapId();
            var current = recoveryMap || pending || $gameMap.mapId();
            var broken = operation ? contextCopy(operation.fields) : { map: current };
            broken.map = current;
            if (error) broken.stack = String(error.stack || error).slice(0, 4096);
            record("explore-error", authored ? "Authored map work did not settle" : "Engine resource stopped the map", broken);
            inaccessibleMaps.add(current);
            // A sampled event can lead onto another map. That map's failure
            // ends its own sweep, not the sweep of the map being sampled.
            var kept = sweep && sweep.map !== current && !inaccessibleMaps.has(sweep.map) ? sweep : null;
            if (authored) defer(current, sweep && sweep.map === current ? sweep.events : null, true);
            sweep = kept;
            operation = null;
            clearMapWork();
            // MZ keeps checking every cached bitmap while a scene loads. Its
            // reset drops the failed file along with ordinary transient images.
            if (typeof ImageManager !== "undefined" && ImageManager.clear) ImageManager.clear();
            // Play restores its last checkpoint on another map instead.
            if (controller && controller.playing() && controller.brokenMap(current)) return;
            var open = function (id) { return !inaccessibleMaps.has(id); };
            recoveryMap = kept ? kept.map : first(mapIds.slice(mapIndex), open);
            // A later pass gives the blocked maps their next visit; the
            // remaining common events still need a map to run on.
            if (!recoveryMap && nextPass()) recoveryMap = first(mapIds, open);
            if (!recoveryMap && commonIndex < commonIds.length) recoveryMap = first(allMapIds, open);
            if (!recoveryMap) {
                finish(authored ? "authored-map-blocked" : "engine-failed");
                return;
            }
            recoveryDeadline = clock() + config.eventMs;
            $gamePlayer.reserveTransfer(recoveryMap, 0, 0, 2, 2);
            SceneManager.clearStack();
            gotoMap(recoveryMap);
            if (phase === "menus") {
                menuTasks = menuTasks.filter(function (task) { return !task.symbol && !task.closeMain; });
            }
        }

        function reloadMismatchedMap(scene, error) {
            // MV 1.6 Game_Event.page resolves its event against the current
            // $dataMap. A cancelled transfer can leave an asynchronous map
            // response installed after the runtime events were constructed.
            if (!(scene instanceof Scene_Map) || !scene._mapLoaded ||
                SceneManager.isSceneChanging() || typeof $dataMap === "undefined" ||
                !$dataMap || !Array.isArray($dataMap.events) ||
                typeof $gamePlayer.requestMapReload !== "function" ||
                !$gameMap.events().some(function (event) {
                    // Dynamic events can resolve correctly from a plugin's
                    // own table even if there is no slot in $dataMap.events.
                    if (typeof event.event !== "function") return false;
                    try { return !event.event(); }
                    catch (failure) { return false; }
                })) {
                return false;
            }
            var map = $gameMap.mapId();
            if (reloadedMaps.has(map)) {
                skipBrokenMap(error);
                return true;
            }
            reloadedMaps.add(map);
            issue("Map data no longer matches the active events; reloading", error);
            operation = null;
            clearMapWork();
            recoveryMap = map;
            recoveryDeadline = clock() + config.eventMs;
            $gamePlayer.reserveTransfer(map, $gamePlayer.x, $gamePlayer.y, $gamePlayer.direction(), 2);
            $gamePlayer.requestMapReload();
            gotoMap();
            return true;
        }

        function recoverMVImage(url, graphics, resources) {
            // MV 1.6's ResourceHandler stops SceneManager outside updateScene
            // after exhausting its retries. This runs after the callback has
            // enqueued the failed image's retry and stopped the manager.
            if (ended || phase === "title" || !/^img\//i.test(url) ||
                !SceneManager._stopped || !Array.isArray(resources._reloaders) ||
                resources._reloaders.length !== 1) return;
            skipBrokenMap(new Error("Failed to load: " + url));
            if (ended) return;
            graphics.eraseLoadingError();
            resources._reloaders.length = 0;
            SceneManager.resume();
        }

        function choose(size) {
            // LCG with unsigned 32-bit arithmetic. Scale high bits so choices
            // with two or four entries also vary across visits.
            seed = (Math.imul(seed, 1664525) + 1013904223) >>> 0;
            return Math.floor(seed / 4294967296 * size);
        }

        function advanceMessage(window, original, args) {
            if (ended) return original.apply(window, args);
            // The engine calls isTriggered both while printing and while
            // paused. Fast reveal is handled separately from page dismissal.
            if (!window.pause) return false;
            var now = clock();
            if (!pauses.has(window)) pauses.set(window, now);
            if (now - pauses.get(window) < hold) return false;
            draw();
            pauses.delete(window);
            lastInput = now;
            if (controller) controller.message();
            return true;
        }

        function active(window) {
            return window && window.active && (!window.isOpen || window.isOpen());
        }

        function acceptInput(scene) {
            if (clock() - lastInput < hold) return;
            var choices = scene._choiceListWindow || scene._choiceWindow ||
                (scene._messageWindow && scene._messageWindow._choiceWindow);
            var number = scene._numberInputWindow ||
                (scene._messageWindow && scene._messageWindow._numberWindow);
            var item = scene._eventItemWindow ||
                (scene._messageWindow && scene._messageWindow._itemWindow);
            if (active(choices) && choices.maxItems() > 0) {
                draw();
                var pick = choose(choices.maxItems());
                if (controller) pick = controller.choice(pick, choices.maxItems());
                choices.select(pick);
                choices.processOk();
            } else if (active(number)) {
                draw();
                number.processOk();
            } else if (active(item) && item.isCancelEnabled()) {
                draw();
                item.processCancel();
            } else if (operation && operation.kind === "menu" && operation.reached &&
                    engineClass("Scene_Name") && scene instanceof Scene_Name && active(scene._inputWindow)) {
                draw();
                operation.closing = true;
                scene.onInputOk();
            } else {
                return;
            }
            lastInput = clock();
        }

        function observeCommand(interpreter) {
            if (ended || !operation) return true;
            var command = interpreter.currentCommand();
            if (!command) return true;
            var op = operation;
            if (++op.steps > config.steps) return false;
            var list = interpreter._list;
            var positions = op.positions;
            // A repeated jump to an already visited command is not progress.
            if (!op.lists) op.lists = new Map();
            if (!op.lists.has(list)) op.lists.set(list, op.lists.size);
            var position = op.lists.get(list) + ":" + interpreter._index;
            if (!positions.has(position)) {
                positions.add(position);
                op.progressAt = clock();
            }
            if (!op.reached && op.list === list) {
                op.reached = true;
                op.interpreter = interpreter;
                record("explore-" + op.kind, "Interpreter started", op.fields);
            }
            if (command.code === 201 && Array.isArray(command.parameters)) {
                // A forced event can reach Transfer Player before its map
                // variable is set. MV 1.6/MZ 1.3 command201 use that value as
                // the map ID. Yield here while the current scene is intact.
                var params = command.parameters;
                var target = params[0] === 0 ? params[1] : $gameVariables.value(params[1]);
                var numericTarget = typeof target === "string" ? Number(target) : target;
                if (!Number.isInteger(numericTarget) || numericTarget <= 0) {
                    op.invalidTransfer = true;
                    return false;
                }
            }
            return true;
        }

        function observeWait(interpreter, original, args) {
            var before = interpreter._waitCount;
            var waiting = original.apply(interpreter, args);
            // MV 1.6.2 and MZ 1.3.3 decrement an authored Wait command
            // once per interpreter update. Shortening it can erase a picture
            // before its asynchronous load callback has assigned a bitmap.
            if (operation && waiting && interpreter._waitCount < before) {
                var active = operation.interpreter;
                while (active) {
                    if (active === interpreter) {
                        operation.progressAt = clock();
                        break;
                    }
                    active = active._childInterpreter;
                }
            }
            return waiting;
        }

        function title(scene) {
            if (titleAttempted || clock() - phaseAt < hold) return;
            var commands = scene._commandWindow;
            var entries = commands && Array.isArray(commands._list) ? commands._list : [];
            var start = first(entries, function (entry) {
                return entry.enabled && /^(?:new[_-]?game|start[_-]?(?:new[_-]?)?game|start)$/i.test(entry.symbol) &&
                    commands.isHandled(entry.symbol);
            });
            if (!start && commands && commands._handlers) {
                start = first(entries, function (entry) {
                    var handler = commands._handlers[entry.symbol];
                    if (!entry.enabled || typeof handler !== "function") return false;
                    var bound = /^bound ([\w$]+)$/.exec(handler.name);
                    if (bound) handler = scene[bound[1]];
                    return typeof handler === "function" &&
                        /\b(?:DataManager\s*\.\s*setupNewGame|this\s*\.\s*commandNewGame)\s*\(/.test(
                            Function.prototype.toString.call(handler)
                        );
                });
            }
            draw();
            if (start) {
                titleAttempted = true;
                commands.select(commands._list.indexOf(start));
                commands.callHandler(start.symbol);
            } else if (typeof scene.commandNewGame === "function") {
                titleAttempted = true;
                scene.commandNewGame();
            }
            if (titleAttempted) record("explore-title", "New game command called", {});
        }

        function bootScene(scene) {
            return engineClass("Scene_Boot") && scene instanceof Scene_Boot;
        }

        function standardTitle(scene) {
            return (engineClass("Scene_Title") && scene instanceof Scene_Title) ||
                (scene._commandWindow && /Title/i.test(scene.constructor.name));
        }

        function resumeTarget() {
            var skip = resume.skip || [];
            var ids = $dataMapInfos.filter(Boolean).map(function (info) { return info.id; });
            var after = ids.indexOf(resume.after);
            return first(ids.slice(after + 1), function (id) { return skip.indexOf(id) === -1; });
        }

        function startDirectly(scene, why) {
            // The same steps as Scene_Title.prototype.commandNewGame, for
            // plugin title or splash scenes without a usable command window.
            titleAttempted = true;
            titleDirect = true;
            draw();
            var target = resume ? resumeTarget() : 0;
            if (resume && !target) {
                finish("completed");
                return;
            }
            var fields = { scene: scene.constructor.name || null, why: why };
            // Name the target so a freeze while it loads is placed there.
            if (target) fields.map = target;
            record("explore-title", "New game started directly", fields);
            DataManager.setupNewGame();
            // A restarted run continues on the map after the one that froze.
            if (target) $gamePlayer.reserveTransfer(target, 0, 0, 2, 0);
            if (typeof scene.fadeOutAll === "function") scene.fadeOutAll();
            SceneManager.goto(Scene_Map);
        }

        function titleStep(scene, now) {
            if (bootScene(scene)) return;
            if (!titleSceneAt) titleSceneAt = now;
            if (titleDirect) return;
            if (resume && resume.checkpoint) {
                // Play resumes from its last checkpoint; without one it
                // starts over from the title.
                if (now - titleSceneAt < hold) return;
                if (controller && controller.resume(scene)) {
                    titleAttempted = true;
                    titleDirect = true;
                    return;
                }
                resume = null;
            } else if (resume) {
                if (now - titleSceneAt >= hold) startDirectly(scene, "resume");
                return;
            }
            if (standardTitle(scene)) title(scene);
            if (titleDirect) return;
            var commands = scene._commandWindow;
            var usable = commands && Array.isArray(commands._list) && commands._list.length > 0;
            if (!titleAttempted && !usable && now - titleSceneAt >= config.titleHoldMs) {
                startDirectly(scene, "no-command-window");
            } else if (now - titleSceneAt >= config.titleMapMs) {
                startDirectly(scene, titleAttempted ? "no-map-after-command" : "no-new-game-command");
            }
        }

        function directCommands(scene) {
            var window = scene._commandWindow;
            if (!window || !Array.isArray(window._list) || !window._handlers) return [];
            var standard = ["item", "skill", "equip", "status", "options", "save", "load", "gameEnd"];
            return window._list.filter(function (command) {
                if (!command.enabled || standard.indexOf(command.symbol) !== -1) return false;
                var handler = window._handlers[command.symbol];
                if (typeof handler !== "function") return false;
                var bound = /^bound ([\w$]+)$/.exec(handler.name);
                if (bound) handler = scene[bound[1]];
                // Same conservative custom-menu rule as the boot guard.
                return typeof handler === "function" &&
                    /^(?:[^{}=>]*\([^()]*\)\s*(?:=>\s*)?|\w+\s*=>\s*)\{\s*(?:return\s+)?SceneManager\s*\.\s*push\s*\(\s*[\w$.]+\s*\)\s*;?\s*\}$/.test(
                        Function.prototype.toString.call(handler)
                    );
            }).map(function (entry) { return entry.symbol; });
        }

        function menu(scene) {
            var now = clock();
            progress("menus", menuTotal - menuTasks.length -
                (operation && !operation.reached ? 1 : 0), menuTotal);
            if (!operation) {
                var task = menuTasks.shift();
                if (!task) {
                    changePhase("content");
                    return;
                }
                var parent = scene;
                if (task.symbol) {
                    var window = scene._commandWindow;
                    var index = window && window._list.findIndex(function (entry) {
                        return entry.enabled && entry.symbol === task.symbol;
                    });
                    if (typeof index !== "number" || index < 0) {
                        record("explore-error", "Custom command unavailable", { command: task.symbol });
                        return;
                    }
                    window.select(index);
                    window.callHandler(task.symbol);
                } else if (task.name === "Scene_Menu" && typeof scene.callMenu === "function") {
                    scene.callMenu();
                    if (!SceneManager.isSceneChanging()) SceneManager.push(task.scene);
                } else {
                    SceneManager.push(task.scene);
                    if (task.args) SceneManager.prepareNextScene.apply(SceneManager, task.args);
                }
                var op = begin("menu", config.eventMs, { menu: task.name || task.symbol });
                op.task = task;
                op.parent = parent.constructor;
                return;
            }
            var current = operation;
            if (current.closing) {
                if (scene instanceof current.parent) operation = null;
                return;
            }
            if (scene instanceof current.parent) return;
            if (!current.reached) {
                current.reached = true;
                current.progressAt = now;
                record("explore-menu", "Menu scene opened", {
                    scene: scene.constructor.name, command: current.task.symbol || null
                });
                if (current.task.name === "Scene_Menu") {
                    var custom = directCommands(scene).map(function (symbol) { return { symbol: symbol }; });
                    if (custom.length) {
                        // The main menu stays open while its custom commands run.
                        menuTasks = custom.concat([{ closeMain: true }], menuTasks);
                        menuTotal += custom.length + 1;
                        operation = null;
                    }
                }
                return;
            }
            if (now - current.progressAt < hold * 2) return;
            draw();
            if (current.task.name === "Scene_Shop" && !current.buyOpened && typeof scene.commandBuy === "function") {
                current.buyOpened = true;
                current.progressAt = now;
                scene.commandBuy();
                return;
            }
            // The name scene can pop itself through onInputOk.
            current.closing = true;
            SceneManager.pop();
        }

        function planMenus() {
            var actor = $gameParty.members()[0];
            var good = typeof $dataItems !== "undefined" && first($dataItems, function (item) {
                return item && item.name;
            });
            var names = ["Scene_Menu", "Scene_Item", "Scene_Skill", "Scene_Equip",
                "Scene_Status", "Scene_Options", "Scene_Save", "Scene_Load"];
            names.forEach(function (name) {
                var scene = engineClass(name);
                if (scene && (actor || !/^Scene_(Skill|Equip|Status)$/.test(name))) {
                    menuTasks.push({ name: name, scene: scene });
                }
            });
            if (good && engineClass("Scene_Shop")) {
                menuTasks.push({ name: "Scene_Shop", scene: Scene_Shop, args: [[[0, good.id, 0, 0]], false] });
            }
            if (actor && engineClass("Scene_Name")) {
                menuTasks.push({ name: "Scene_Name", scene: Scene_Name, args: [actor.actorId(), 12] });
            }
            menuTotal = menuTasks.length;
        }

        function content() {
            progress("maps", mapsSwept, allMapIds.length);
            var now = clock();
            if (operation) {
                if (operation.kind === "transfer") {
                    if ($gameMap.mapId() !== sweep.map || $gamePlayer.isTransferring()) return;
                    operation = null;
                } else {
                    if (now - operation.at < hold || $gameMap.isEventRunning() ||
                        $gameMessage.isBusy() || $gamePlayer.isTransferring()) return;
                    if (!operation.reached) issue("Interpreter did not run the selected event");
                    draw();
                    operation = null;
                    return;
                }
            }
            // An autorun or parallel event can leave a transfer reserved
            // outside a driver operation. Give it the same bounded interval
            // as a sampled event before starting work on the next map.
            if ($gamePlayer.isTransferring() || $gameMap.isEventRunning() || $gameMessage.isBusy()) {
                begin("authored", config.eventMs, { map: $gameMap.mapId() }).reached = true;
                return;
            }
            if (!sweep) {
                while (inaccessibleMaps.has(mapIds[mapIndex])) mapIndex++;
            }
            // Common events interleave with the first pass. The rest run
            // after the last pass: their switches can start authored work
            // that blocks every map.
            var mapsLeft = mapIndex < mapIds.length || passMaps().length > 0;
            if (!sweep && commonIndex < commonIds.length &&
                    ((pass === 1 && commonIndex <= mapIndex) || !mapsLeft)) {
                var common = commonIds[commonIndex++];
                var op = begin("common", config.eventMs, { common: common.id, map: $gameMap.mapId() });
                op.list = common.list;
                $gameTemp.reserveCommonEvent(common.id);
                if (!$gameMap.isEventRunning()) $gameMap._interpreter.setupReservedCommonEvent();
                return;
            }
            if (!sweep) {
                if (mapIndex >= mapIds.length) {
                    if (nextPass()) return;
                    finish("completed");
                    return;
                }
                var next = mapIds[mapIndex++];
                sweep = { map: next, deadline: now + config.mapMs, events: null,
                    resume: deferredEvents[next] || null };
                delete deferredEvents[next];
            }
            if ($gameMap.mapId() !== sweep.map) {
                begin("transfer", config.eventMs, { map: sweep.map });
                // Use the engine's normal data-load and scene-recreation path.
                $gamePlayer.reserveTransfer(sweep.map, 0, 0, 2, 2);
                return;
            }
            if (!sweep.events) {
                record("explore-map-sweep", "Map sweep started", { map: sweep.map, pass: pass });
                sweep.events = sweep.resume ||
                    $gameMap.events().map(function (event) { return event.eventId(); });
            }
            if (!sweep.events.length) {
                completedMaps.add(sweep.map);
                sweep = null;
                mapsSwept++;
                progress("maps", mapsSwept, allMapIds.length);
                return;
            }
            var event = $gameMap.event(sweep.events.shift());
            if (!event || !event.page() || !event.list() || event.list().length <= 1) return;
            var current = begin("event", config.eventMs, {
                map: sweep.map, event: event.eventId(), page: event._pageIndex + 1
            });
            current.list = event.list();
            event.start();
            if (!$gameMap.isEventRunning()) $gameMap.setupStartingMapEvent();
        }

        function battleStep(scene) {
            var now = clock();
            if (controller) controller.battle(scene);
            if (!battle || battle.scene !== scene) {
                battle = { scene: scene, at: now, won: false };
                record("explore-battle", "Battle scene opened", {
                    troop: $gameTroop && $gameTroop._troopId || null
                });
            }
            var finishAfter = Math.min(config.eventMs / 2, config.stallMs / 2, 3500);
            progress("battles", Math.min(finishAfter, Math.floor((now - battle.at) / 250) * 250), finishAfter);
            if (now - battle.at >= finishAfter && !battle.won) {
                var enemies = $gameTroop.aliveMembers();
                if (enemies.length) {
                    enemies.forEach(function (enemy) { enemy.setHp(0); });
                    battle.won = true;
                    if (typeof BattleManager !== "undefined" && BattleManager.checkBattleEnd) {
                        BattleManager.checkBattleEnd();
                    }
                }
            }
            if (now - lastInput < hold || $gameMessage.isBusy()) return;
            var windows = [scene._partyCommandWindow, scene._actorCommandWindow,
                scene._enemyWindow, scene._actorWindow, scene._skillWindow, scene._itemWindow];
            var current = first(windows, active);
            if (!current || current.maxItems() === 0) return;
            if (current.index() < 0 || (current.isCurrentItemEnabled && !current.isCurrentItemEnabled())) {
                for (var index = 0; index < current.maxItems(); index++) {
                    current.select(index);
                    if (!current.isCurrentItemEnabled || current.isCurrentItemEnabled()) break;
                }
            }
            if (current.isCurrentItemEnabled && !current.isCurrentItemEnabled()) {
                if (current.isCancelEnabled && current.isCancelEnabled()) current.processCancel();
            } else {
                current.processOk();
            }
            lastInput = now;
        }

        function step() {
            if (ended) return;
            var now = clock();
            if (now - started >= config.totalMs) {
                finish("game-budget");
                return;
            }
            var scene = ready();
            if (recoveryMap && now >= recoveryDeadline) {
                skipBrokenMap(new Error("Map recovery transfer timed out"));
                return;
            }
            if (operation && operation.invalidTransfer) {
                recoverOperation("Transfer target is unset or invalid in the sampled event state", scene);
                return;
            }
            // A transfer can be loading forever with no ready scene.
            if (sweep && now >= sweep.deadline) {
                if (operation && operation.kind !== "transfer" &&
                    now < operation.deadline && loadingTransfer(SceneManager._scene)) {
                    // Let an interpreter's in-flight request reach its own
                    // deadline before issuing another load for $dataMap.
                    return;
                }
                if (operation && operation.kind === "transfer") {
                    skipBrokenMap(new Error("Map budget expired during transfer"));
                    return;
                }
                if (!operation) begin("map-sweep", config.mapMs, { map: sweep.map });
                defer(sweep.map, sweep.events, false);
                sweep = null;
                recover("Map budget expired", scene);
                return;
            }
            if (operation && (now >= operation.deadline || operation.steps > config.steps ||
                    ((operation.kind === "common" || operation.kind === "event") &&
                     now - operation.progressAt >= idle))) {
                if (operation.kind === "transfer") {
                    skipBrokenMap(new Error("Map transfer timed out"));
                    return;
                }
                recoverOperation(operation.steps > config.steps ? "Interpreter step cap" :
                    now >= operation.deadline ? "Operation time cap" : "Interpreter stalled", scene);
                return;
            }
            if (phase === "title" && now - phaseAt >= config.bootMs) {
                var stuck = SceneManager._scene;
                operation = null;
                record("explore-error", "First map did not start", {
                    phase: phase, operation: phase,
                    scene: stuck && stuck.constructor ? stuck.constructor.name || null : null,
                    direct: titleDirect, command: titleAttempted
                });
                finish("title-failed");
                return;
            }
            if (!scene) return;
            try {
                if (scene instanceof Scene_Map) {
                    battle = null;
                    var map = $gameMap.mapId();
                    if (map && map !== lastMap) record("explore-map", "Map scene opened", { map: map });
                    lastMap = map;
                    if (recoveryMap === map) recoveryMap = 0;
                    if (phase === "title") {
                        mapIds = $dataMapInfos.filter(Boolean).map(function (info) { return info.id; });
                        allMapIds = mapIds.slice();
                        commonIds = $dataCommonEvents.filter(Boolean);
                        if (controller) {
                            controller.begin(map, !!resume);
                            // Play lets the opening run as it is authored.
                            changePhase("content");
                        } else if (resume) {
                            (resume.skip || []).forEach(function (id) { inaccessibleMaps.add(id); });
                            commonIds = commonIds.filter(function (common) {
                                return (resume.commons || []).indexOf(common.id) === -1;
                            });
                            mapIndex = mapIds.indexOf(resume.after) + 1;
                            commonIndex = Math.min(commonIds.length, mapIndex);
                            mapsSwept = resume.swept || 0;
                            if (resume.menus) progress("menus", resume.menus.done, resume.menus.total);
                            record("explore-resume", "Run resumed after a freeze", {
                                map: map, after: resume.after
                            });
                        }
                        if (!controller) changePhase("intro");
                    }
                }
                if (recoveryMap) return;
                acceptInput(scene);
                if (SceneManager.isSceneChanging()) return;
                if (engineClass("Scene_Battle") && scene instanceof Scene_Battle) {
                    battleStep(scene);
                    if (!operation && now - battle.at >= config.eventMs) recover("Battle scene timed out", scene);
                    return;
                }
                if (phase === "title") {
                    titleStep(scene, now);
                } else if (phase === "intro") {
                    if (now - phaseAt >= config.eventMs) recover("Intro time cap", scene);
                    else if (!(scene instanceof Scene_Map) || $gameMessage.isBusy() || $gameMap.isEventRunning() ||
                            now - phaseAt < hold) return;
                    // A restarted run already covered the menus.
                    if (resume) {
                        changePhase("content");
                        return;
                    }
                    planMenus();
                    changePhase("menus");
                } else if (phase === "menus") {
                    if (!operation && menuTasks[0] && menuTasks[0].closeMain) {
                        menuTasks.shift();
                        SceneManager.pop();
                    } else {
                        menu(scene);
                    }
                } else if (controller && controller.playing() && !operation) {
                    if (scene instanceof Scene_Map) controller.content(scene, now);
                    else controller.scene(scene, now);
                } else if (scene instanceof Scene_Map) {
                    content();
                } else if (!operation) {
                    recoverAuthored("Unexpected scene during content sweep", scene, $gameMap.mapId());
                }
            } catch (error) {
                recover("Explorer step failed", scene, error);
            }
        }

        function update(original, owner, args, schedule) {
            if (ended) return original.apply(owner, args);
            frameAt = clock();
            frameToken++;
            if (rendererStalled) {
                record("explore-render-resumed", "Scene updates resumed", { phase: phase, map: lastMap });
                rendererStalled = false;
            }
            try {
                original.apply(owner, args);
            } catch (error) {
                // Engine exception handling normally stops the render loop.
                // Report here and clear the active interpreter before retrying.
                var audio = Array.isArray(error) && error[0] === "LoadError" &&
                    /(^|\/)audio\//.test(String(error[1]));
                if (controller && controller.playing() && audio && typeof AudioManager !== "undefined") {
                    // Play: a missing sound does not make the map broken.
                    // The resource record already logs it; drop the failed
                    // buffers so the engine stops re-throwing.
                    AudioManager.stopAll();
                } else if (controller && controller.playing() && phase !== "title" &&
                        controller.sceneFailed(error)) {
                    // Play restored a checkpoint after repeated failures.
                } else if (phase !== "title" && Array.isArray(error) && error[0] === "LoadError") {
                    skipBrokenMap(error);
                } else if (phase === "title" || !reloadMismatchedMap(owner._scene, error)) {
                    recover("Engine scene update failed", owner._scene, error);
                }
            }
            if (schedule) schedule(step);
            else step();
        }

        function guardCommand(interpreter) {
            // Diagnostics only: an autorun that finishes without a Wait is
            // set up again in the same Game_Map.updateInterpreter loop, so
            // the engine's own per-update freeze check never yields.
            if (ended || !config.diagnostic || !interpreter._list) return true;
            var count = frameCommands.get(interpreter);
            if (!count || count.frame !== frameToken) {
                count = { frame: frameToken, commands: 0 };
                frameCommands.set(interpreter, count);
            }
            if (++count.commands <= config.frameCommands) return true;
            var map = $gameMap ? $gameMap.mapId() : 0;
            var id = interpreter._eventId || 0;
            var event = id && $gameMap && $gameMap.event(id);
            var page = event && typeof event._pageIndex === "number" ? event._pageIndex + 1 : null;
            var key = [map, id, page, interpreter._list.length].join(":");
            if (!neverWaits.has(key)) {
                neverWaits.add(key);
                record("explore-error", "Event loop never waits", {
                    map: map, event: id || null, page: page, operation: operation ? operation.kind : phase
                });
                if (controller && controller.playing()) controller.neverWaits();
            }
            // End this list; the interpreter terminates on its next update.
            interpreter._index = interpreter._list.length;
            if (operation) operation.progressAt = clock();
            return false;
        }

        function mapLoading() {
            // A map can block the main loop while it loads or starts, before
            // the explorer sees its scene. Name it first for the driver.
            if (ended || !config.diagnostic || typeof $gamePlayer === "undefined" || !$gamePlayer) return;
            var map = $gamePlayer.isTransferring() ? $gamePlayer.newMapId() : $gameMap && $gameMap.mapId();
            if (map) record("explore-map-load", "Map scene created", { map: map });
        }

        function heartbeat() {
            // The driver treats a silent log as a blocked main loop.
            if (ended || !config.diagnostic || clock() - beatAt < 10000) return;
            beatAt = clock();
            record("explore-alive", "Main loop alive", { phase: phase, map: lastMap });
        }

        function checkRenderer() {
            if (ended || rendererStalled || clock() - frameAt < idle) return;
            rendererStalled = true;
            var fields = operation ? contextCopy(operation.fields) : { map: lastMap };
            fields.phase = phase;
            fields.operation = operation ? operation.kind : phase;
            record("explore-render-stalled", "Scene updates stopped", fields);
        }

        if (makeController) {
            controller = makeController({
                record: record, clock: clock, draw: draw, clearMapWork: clearMapWork,
                // "--driver play" ends the run when play gives up; only
                // play-then-sweep hands the maps play never reached to the
                // sweep.
                sweepAfter: config.sweepAfter === true,
                finish: finish,
                playProgress: function (done, total) { progress("playing", done, total); },
                startMenus: function () {
                    planMenus();
                    changePhase("menus");
                },
                startSweep: function (maps, commons) {
                    // The labelled out-of-context fallback, on maps play
                    // never reached.
                    mapIds = maps;
                    allMapIds = maps.slice();
                    mapIndex = 0;
                    pass = 1;
                    deferred = [];
                    deferredEvents = {};
                    commonIds = commons;
                    commonIndex = 0;
                    mapsSwept = 0;
                    sweep = null;
                    changePhase("content");
                }
            });
        }

        function forward(name) {
            return function () {
                if (!ended && controller && controller[name]) controller[name].apply(null, arguments);
            };
        }

        return { step: step, update: update, choose: choose, advanceMessage: advanceMessage,
            eventStarted: forward("eventStarted"), stateChanged: forward("stateChanged"),
            command: forward("command"), beforeMapCreate: forward("beforeMapCreate"),
            recoverMVImage: recoverMVImage, observeWait: observeWait, checkRenderer: checkRenderer,
            observeCommand: observeCommand, guardCommand: guardCommand, heartbeat: heartbeat,
            mapLoading: mapLoading, running: function () { return !ended; } };
    }

    if (typeof module !== "undefined" && module.exports && typeof SceneManager === "undefined") {
        module.exports = driver;
        return;
    }
    if (typeof require !== "function" || typeof process === "undefined" || !process.env.RPGMRT_EXPLORER) return;
    var fs = require("fs");
    var path = require("path");
    var config = JSON.parse(process.env.RPGMRT_EXPLORER);
    var root = process.cwd();
    while (!fs.existsSync(path.join(root, ".rpgmrt-source"))) {
        var parent = path.dirname(root);
        if (parent === root) return;
        root = parent;
    }
    var file = path.join(root, "rpgmrt-game-errors.jsonl");
    if (!fs.lstatSync(file).isFile()) return;
    function record(kind, message, context) {
        fs.appendFileSync(file, JSON.stringify({
            v: 1, run: process.env.RPGMRT_BOOT_RUN, at: new Date().toISOString(),
            kind: kind, message: message, context: context
        }) + "\n");
    }

    var clock = typeof performance === "undefined" ? Date.now : performance.now.bind(performance);
    var play = (config.driver === "play" || config.driver === "play-then-sweep") &&
        typeof RPGMrtPlayer !== "undefined";
    // The checkpoint and play state live in the disposable copy.
    var stateFile = path.join(root, "rpgmrt-play-state.json");
    var store = {
        read: function () { return fs.readFileSync(stateFile, "utf8"); },
        write: function (text) {
            fs.writeFileSync(stateFile + ".tmp", text);
            fs.renameSync(stateFile + ".tmp", stateFile);
        }
    };
    if (play && !config.resume) {
        try { fs.unlinkSync(stateFile); } catch (error) { /* first launch */ }
    }
    // The monitor labels each snapshot with where its text was seen.
    if (config.diagnostic) window.RPGMrtExploreContext = play ? "play" : "sweep";
    // Play runs the game several engine updates per rendered frame
    // (diagnostics only): walking, waits and cutscenes take less of the
    // budget, and every update still goes through the engine.
    var speed = play ? Math.max(1, Math.min(4, Number(config.speed) || 3)) : 1;
    if (play) config.speed = speed;
    // Play: a bitmap's load listener can run after its picture or window is
    // gone (more often at a higher speed). Outside a scene update the engine
    // would stop the game; log it as an engine error and go on.
    if (play && typeof Bitmap !== "undefined" && Bitmap.prototype.addLoadListener) {
        var addLoadListener = Bitmap.prototype.addLoadListener;
        Bitmap.prototype.addLoadListener = function (listener) {
            return addLoadListener.call(this, function () {
                try {
                    return listener.apply(this, arguments);
                } catch (error) {
                    record("console_error", "Load listener failed: " + String(error && error.message || error).slice(0, 200), {
                        map: typeof $gameMap !== "undefined" && $gameMap ? $gameMap.mapId() : 0,
                        stack: String(error && error.stack || error).slice(0, 2048)
                    });
                }
            });
        };
    }
    if (speed > 1 && typeof SceneManager !== "undefined") {
        if (typeof SceneManager.determineRepeatNumber === "function") {
            // MZ: the ticker's repeat count per frame.
            var repeat = SceneManager.determineRepeatNumber;
            SceneManager.determineRepeatNumber = function () {
                return repeat.apply(this, arguments) * speed;
            };
        } else if (typeof SceneManager._deltaTime === "number") {
            // MV: the fixed step of the update accumulator.
            SceneManager._deltaTime = SceneManager._deltaTime / speed;
        }
    }
    var run = driver(config, record, clock, play ? function (api) {
        return RPGMrtPlayer.controller(config, api, store);
    } : null);
    function wrap(owner, name, hook) {
        var original = owner[name];
        if (typeof original !== "function") return;
        owner[name] = function () { return hook.call(this, original, arguments); };
    }

    // Install after all game plugins have loaded so their replacements are
    // preserved. The engine calls SceneManager.run from window.onload.
    window.addEventListener("load", function () {
        var queued = false;
        function afterFrame(step) {
            if (queued) return;
            queued = true;
            // MV 1.6.2 renderScene and MZ 1.3.3 Graphics._onTick render
            // after updateScene. A plugin's stop() can remove scene contents
            // during a push, so the driver changes scenes after this frame.
            setTimeout(function () {
                queued = false;
                try { step(); }
                catch (e) { /* A diagnostics failure must not interrupt the game. */ }
            }, 0);
        }
        wrap(SceneManager, "updateScene", function (original, args) {
            return run.update(original, this, args, afterFrame);
        });
        if (typeof ResourceHandler !== "undefined" && typeof Graphics.eraseLoadingError === "function") {
            wrap(Graphics, "printLoadingError", function (original, args) {
                var result = original.apply(this, args);
                var graphics = this;
                var url = args[0];
                setTimeout(function () { run.recoverMVImage(url, graphics, ResourceHandler); }, 0);
                return result;
            });
        }
        wrap(Game_Interpreter.prototype, "executeCommand", function (original, args) {
            if (play) run.command(this);
            return run.guardCommand(this) && run.observeCommand(this) && original.apply(this, args);
        });
        if (play) {
            wrap(Game_Event.prototype, "start", function (original, args) {
                var result = original.apply(this, args);
                run.eventStarted(this);
                return result;
            });
            [Game_Switches, Game_SelfSwitches].forEach(function (owner) {
                if (typeof owner !== "undefined") {
                    wrap(owner.prototype, "onChange", function (original, args) {
                        run.stateChanged();
                        return original.apply(this, args);
                    });
                }
            });
        }
        if (config.diagnostic && typeof Scene_Map !== "undefined") {
            wrap(Scene_Map.prototype, "create", function (original, args) {
                run.mapLoading();
                if (play) run.beforeMapCreate();
                return original.apply(this, args);
            });
        }
        wrap(Window_Message.prototype, "isTriggered", function (original, args) {
            return run.advanceMessage(this, original, args);
        });
        wrap(Window_Message.prototype, "updateShowFast", function (original, args) {
            if (run.running() && !this.pause) this._showFast = true;
            return original.apply(this, args);
        });
        wrap(Window_Message.prototype, "updateWait", function (original, args) {
            if (run.running()) this._waitCount = Math.min(this._waitCount, 4);
            return original.apply(this, args);
        });
        wrap(Window_ScrollText.prototype, "scrollSpeed", function (original, args) {
            return original.apply(this, args) * (run.running() ? 16 : 1);
        });
        wrap(Game_Interpreter.prototype, "updateWaitCount", function (original, args) {
            return run.observeWait(this, original, args);
        });
        record("explore-start", "Explorer ready", config);
        if (config.diagnostic) {
            record("explore-runtime", "Runtime versions", {
                engine: typeof Utils !== "undefined" ? Utils.RPGMAKER_VERSION : null,
                nw: process.versions.nw || process.versions["node-webkit"]
            });
        }
        var watchdog = setInterval(function () {
            try {
                if (run.running()) {
                    run.checkRenderer();
                    run.heartbeat();
                }
                else clearInterval(watchdog);
            } catch (e) { /* A diagnostics failure must not interrupt the game. */ }
        }, 1000);
    });
}());
