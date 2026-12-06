# RPGT interface strings — de: shell.
# Key naming: page-area-thing.

# Shell and status bar
shell-window-title = RPGT (Role Playing Game Translator)
shell-language-clear-error = ui_language konnte nicht gelöscht werden. { $error }
shell-translator-not-configured = Nicht eingerichtet
shell-status-translator = Übersetzer: { $translator }
shell-status-return-to-library = Den Fortschritt sehen Sie in der Bibliothek.

# Native file and folder pickers
picker-game-folder-title = Spieleordner wählen
picker-gguf-file-title = GGUF-Modelldatei wählen
picker-gguf-filter-label = GGUF-Modelle

# Library panel
library-search-placeholder = ⌕ Suchen
library-refresh-tooltip = Bibliothek aktualisieren
library-scanning = Wird durchsucht…
library-scanning-progress = Wird durchsucht { $done }/{ $total }
library-refresh-error = Bibliothek konnte nicht aktualisiert werden
library-filter-all = Alle { $formatted }
library-filter-translated = Übersetzt { $formatted }
library-filter-todo = Nicht übersetzt { $formatted }
library-section-translated = ÜBERSETZT  { $formatted }
library-section-todo = NICHT ÜBERSETZT  { $formatted }
library-section-unsupported = Nicht unterstützt · { $formatted }
library-empty-no-matches = Keine passenden Spiele
library-empty-loading = Spiele werden geladen…
library-empty-nothing = Noch nichts hier
library-empty-add-folder = Spieleordner hinzufügen
library-row-progress-lines =
    { $total ->
        [one] { $translated } / { $total_formatted } Zeile
       *[other] { $translated } / { $total_formatted } Zeilen
    }

# First-run setup wizard
first-run-language-note = Lässt sich pro Spiel ändern.
first-run-translator-note = Lässt sich jederzeit auf der Seite Übersetzer ändern.
first-run-translator-recommended = Empfohlen
first-run-translator-model-detail = { $size } · läuft auf { $device }
first-run-translator-use-model = Dieses Modell verwenden
first-run-translator-download-model = Modell für diesen PC herunterladen
first-run-translator-checking = Es wird geprüft, was dieser PC ausführen kann…
first-run-translator-low-memory = Nicht genug Arbeitsspeicher für das empfohlene Modell.
first-run-translator-local-service = Läuft auf diesem PC
first-run-translator-connect-server = Mit einem Server verbinden…
first-run-action-back = Zurück
first-run-action-continue = Weiter
first-run-action-finish = Fertig

# System check, install guide, and notices
system-check-no-proton = Proton ist nicht installiert. Installieren Sie Steam mit Proton oder GE-Proton, um Windows-Spiele zu spielen.
system-check-guide-proton = Proton installieren
system-check-guide-gamescope = Gamescope installieren
system-check-guide-vc-runtime = Visual C++-Laufzeit installieren
system-check-guide-gpu-driver = GPU-Treiber aktualisieren
system-check-guide-disk-space = Speicherplatz freigeben
system-check-gamescope-notice = Gamescope ist nicht installiert, daher wurde das Spiel in einem normalen Fenster gestartet.
system-check-action-close = Schließen
system-check-action-check-again = Erneut prüfen
system-check-vc-redist-needed = Die Übersetzungssoftware benötigt Microsoft Visual C++ Redistributable (x64).
system-check-vc-redist-body = RPGT konnte es nicht für Sie herunterladen, daher kann Selbst gehostet noch keine lokalen Modelle starten. Installieren Sie es von Microsoft und wählen Sie dann Erneut prüfen.
system-check-vc-redist-still-missing = Fehlt weiterhin. Schließen Sie die Installation ab und prüfen Sie dann erneut.
system-check-vc-redist-offline = Kein Internet auf diesem PC? Laden Sie vc_redist.x64.exe auf einem anderen PC herunter, kopieren Sie die Datei hierher und führen Sie sie aus. Die Installation erfordert Administratorrechte.
system-check-vc-redist-download = Von Microsoft herunterladen
system-check-open-error = { $target } konnte nicht geöffnet werden. { $error }
system-check-popup-heading = Fehlende Software
system-check-popup-summary-play = Installieren Sie Proton, um Windows-Spiele auf diesem PC zu spielen.
system-check-popup-summary-self-host = Selbst gehostet benötigt dies, um Modelle auf diesem PC auszuführen.
system-check-popup-dont-show = Nicht mehr anzeigen
system-check-guide-heading = Installationsanleitung
system-check-guide-open-full = Vollständige Anleitung öffnen
system-check-guide-section-missing = Dieser Abschnitt der Anleitung fehlt.
system-check-settings-notify = Bei Fehlen benachrichtigen
system-check-settings-checked = Geprüft { $time }
system-check-settings-not-checked = Noch nicht geprüft.
system-check-item-proton-ok-affects = Führt Windows-Spiele aus.
system-check-item-proton-missing-title = Proton ist nicht installiert
system-check-item-proton-missing-affects = Windows-Spiele können nicht gespielt werden.
system-check-item-gamescope-missing-title = Gamescope ist nicht installiert
system-check-item-gamescope-missing-affects = Nur nötig, wenn Gamescope eingeschaltet ist.
system-check-item-vc-ok-title = Visual C++-Laufzeit
system-check-item-vc-ok-affects = Selbst gehostet kann lokale Modelle starten.
system-check-item-vc-missing-title = Die Übersetzungssoftware benötigt Microsoft Visual C++ Redistributable (x64)
system-check-item-vc-missing-affects = Selbst gehostet kann keine lokalen Modelle starten.
system-check-item-vc-unknown-title = Visual C++-Laufzeit konnte nicht geprüft werden
system-check-item-vc-unknown-affects = { $reason }. Selbst gehostet kann möglicherweise keine lokalen Modelle starten.
system-check-item-gpu-ok-title = GPU-Treiber: { $backend } auf { $gpu }
system-check-item-gpu-ok-affects = Selbst gehostet übersetzt auf der GPU.
system-check-item-gpu-missing-title = Kein GPU-Treiber für Selbst gehostet auf { $gpu }
system-check-item-gpu-missing-affects = Selbst gehostet übersetzt auf der CPU, was langsamer ist. Nach einem Update des Grafiktreibers kann die GPU genutzt werden.
system-check-item-gpu-unknown-title = Keine GPU gefunden
system-check-item-gpu-unknown-affects = Selbst gehostet nutzt die CPU (langsamer).
system-check-item-disk-ok-title = Speicherplatz: { $size } frei
system-check-item-disk-ok-affects = Im RPGT-Datenordner.
system-check-item-disk-missing-title = Wenig Speicherplatz: { $size } frei
system-check-item-disk-missing-affects = Das Herunterladen eines Modells oder das Anlegen einer Spielkopie kann fehlschlagen. Geben Sie Speicherplatz auf dem Laufwerk mit dem RPGT-Datenordner frei.
system-check-item-disk-unknown-title = Freier Speicherplatz konnte nicht geprüft werden

# Shared widgets
widgets-language-choose = Wählen…
widgets-language-other-placeholder = Andere Sprache…
widgets-language-untested-tooltip = Diese Sprache gehört nicht zu den getesteten Sprachen.
widgets-model-menu-item-context =
    { $count ->
        [one] { $model } · { $tokens } Token
       *[other] { $model } · { $tokens } Token
    }
widgets-model-menu-item-thinks = { $model } · denkt vor dem Antworten nach
widgets-model-menu-item-direct = { $model } · antwortet direkt
widgets-model-menu-item-context-thinks =
    { $count ->
        [one] { $model } · { $tokens } Token · denkt vor dem Antworten nach
       *[other] { $model } · { $tokens } Token · denkt vor dem Antworten nach
    }
widgets-model-menu-item-context-direct =
    { $count ->
        [one] { $model } · { $tokens } Token · antwortet direkt
       *[other] { $model } · { $tokens } Token · antwortet direkt
    }
widgets-model-menu-item-unlisted = { $model } · von diesem Server nicht aufgeführt
widgets-model-unlisted-default = { $model } gehört nicht zu den Modellen, die { $endpoint } anbietet: Ein Lauf verwendet ein angebotenes Modell und vermerkt das im Protokoll
widgets-model-unlisted-custom = { $model } gehört nicht zu den Modellen, die { $endpoint } anbietet: Ein Lauf sendet diesen Namen genau so, und der Server nimmt ihn an oder lehnt ihn ab
widgets-model-pick-placeholder = Modell wählen…
widgets-model-empty = noch nichts aufgeführt: Modelle auflisten verwenden oder einen Namen eingeben
widgets-model-filter-placeholder =
    { $count ->
        [one] { $formatted } Modell filtern…
       *[other] { $formatted } Modelle filtern…
    }
widgets-model-filter-no-matches = kein Modell enthält „{ $query }“: Feld leeren, um alle { $total } zu sehen
widgets-model-other-placeholder = Anderes Modell…
widgets-state-enabled = Aktiviert
widgets-state-disabled = Deaktiviert

# Game section progress card
game-sections-screen = Bildschirm
game-sections-menus = Menüs
game-sections-story = Handlung
game-sections-other = Sonstiges
game-sections-eta-hours = etwa { $formatted } Std.
game-sections-eta-minutes = etwa { $formatted } Min.
game-sections-short-thousands = { $value } Tsd.
game-sections-queued = { $formatted } wartend
game-sections-failed = { $formatted } fehlgeschlagen
game-sections-queued-and-failed = { $queued_formatted } wartend · { $failed_formatted } fehlgeschlagen

# Update notice and settings
update-available-title = RPGT { $version } ist verfügbar
update-available-subtitle = Installiert: { $current }
update-action-install = Installieren
update-action-later = Später
update-action-whats-new = Neuigkeiten
update-downloading-title = RPGT { $version } wird heruntergeladen…
update-downloading-progress = { $received } von { $total } MB
update-downloading-progress-unknown = { $received } MB
update-ready-title = RPGT { $version } ist bereit
update-ready-subtitle = Zum Abschließen neu starten. Ihre Spiele, Einstellungen und Übersetzungen bleiben unverändert.
update-ready-subtitle-busy = Zum Abschließen neu starten.
update-action-restart-now = Jetzt neu starten
update-action-on-next-start = Beim nächsten Start
update-busy-tooltip = Beenden oder stoppen Sie zuerst das laufende Spiel und die Übersetzung
update-cant-self-update-subtitle = RPGT kann seinen eigenen Ordner hier nicht aktualisieren.
update-action-open-download-page = Download-Seite öffnen
settings-updates-check = Beim Start nach Updates suchen
