# RPGT interface strings — English (source of truth): shell.
# Key naming: page-area-thing.

# Shell and status bar
shell-window-title = RPGT (Role Playing Game Translator)
shell-language-clear-error = Could not clear ui_language. { $error }
shell-translator-not-configured = Not configured
shell-status-translator = Translator: { $translator }
shell-status-return-to-library = Return to Library to view progress.

# Native file and folder pickers
picker-game-folder-title = Choose a game folder
picker-gguf-file-title = Choose a GGUF model file
picker-gguf-filter-label = GGUF models

# Library panel
library-search-placeholder = ⌕ Search
library-refresh-tooltip = Refresh library
library-scanning = Scanning…
library-scanning-progress = Scanning { $done }/{ $total }
library-refresh-error = Couldn't refresh library
library-filter-all = All { $formatted }
library-filter-translated = Translated { $formatted }
library-filter-todo = Not translated { $formatted }
library-section-translated = TRANSLATED  { $formatted }
library-section-todo = NOT TRANSLATED  { $formatted }
library-section-unsupported = Not supported · { $formatted }
library-empty-no-matches = No matching games
library-empty-loading = Loading games…
library-empty-nothing = Nothing here
library-empty-add-folder = Add a game folder
library-row-progress-lines =
    { $total ->
        [one] { $translated } / { $total_formatted } line
       *[other] { $translated } / { $total_formatted } lines
    }

# First-run setup wizard
first-run-language-note = You can change this per game.
first-run-translator-note = You can change it any time on the Translator page.
first-run-translator-recommended = Recommended
first-run-translator-model-detail = { $size } · runs on { $device }
first-run-translator-use-model = Use this model
first-run-translator-download-model = Download a model for this PC
first-run-translator-checking = Checking what this PC can run…
first-run-translator-low-memory = Not enough memory for the recommended model.
first-run-translator-local-service = Running on this PC
first-run-translator-connect-server = Connect to a server…
first-run-action-back = Back
first-run-action-continue = Continue
first-run-action-finish = Finish

# System check, install guide, and notices
system-check-no-proton = Proton isn't installed. Install Steam with Proton, or GE-Proton, to play Windows games.
system-check-guide-proton = How to install Proton
system-check-guide-gamescope = How to install Gamescope
system-check-guide-vc-runtime = How to install the Visual C++ runtime
system-check-guide-gpu-driver = How to update GPU drivers
system-check-guide-disk-space = How to free space
system-check-gamescope-notice = Gamescope isn't installed, so the game started in a normal window.
system-check-action-close = Close
system-check-action-check-again = Check again
system-check-vc-redist-needed = Translation software needs the Microsoft Visual C++ Redistributable (x64).
system-check-vc-redist-body = RPGT couldn't download it for you, so Self Host can't start local models yet. Install it from Microsoft, then choose Check again.
system-check-vc-redist-still-missing = Still missing. Finish the installer, then check again.
system-check-vc-redist-offline = No internet on this PC? Download vc_redist.x64.exe on another PC, copy it here and run it. Installing it needs administrator approval.
system-check-vc-redist-download = Download from Microsoft
system-check-open-error = Could not open { $target }. { $error }
system-check-popup-heading = Missing software
system-check-popup-summary-play = Install Proton to play Windows games on this PC.
system-check-popup-summary-self-host = Self Host needs it to run models on this PC.
system-check-popup-dont-show = Don't show again
system-check-guide-heading = Install guide
system-check-guide-open-full = Open full guide
system-check-guide-section-missing = This section of the guide is missing.
system-check-settings-notify = Notify when missing
system-check-settings-checked = Checked { $time }
system-check-settings-not-checked = Not checked yet.
system-check-item-proton-ok-affects = Plays Windows games.
system-check-item-proton-missing-title = Proton isn't installed
system-check-item-proton-missing-affects = Windows games can't be played.
system-check-item-gamescope-missing-title = Gamescope isn't installed
system-check-item-gamescope-missing-affects = Needed only if Gamescope is on.
system-check-item-vc-ok-title = Visual C++ runtime
system-check-item-vc-ok-affects = Self Host can start local models.
system-check-item-vc-missing-title = Translation software needs the Microsoft Visual C++ Redistributable (x64)
system-check-item-vc-missing-affects = Self Host can't start local models.
system-check-item-vc-unknown-title = Couldn't check the Visual C++ runtime
system-check-item-vc-unknown-affects = { $reason }. Self Host may not start local models.
system-check-item-gpu-ok-title = GPU driver: { $backend } on { $gpu }
system-check-item-gpu-ok-affects = Self Host translates on the GPU.
system-check-item-gpu-missing-title = No GPU driver for Self Host on { $gpu }
system-check-item-gpu-missing-affects = Self Host translates on the CPU, which is slower. Updating the graphics driver lets it use the GPU.
system-check-item-gpu-unknown-title = No GPU found
system-check-item-gpu-unknown-affects = Self Host will use the CPU (slower).
system-check-item-disk-ok-title = Disk space: { $size } free
system-check-item-disk-ok-affects = In the RPGT data folder.
system-check-item-disk-missing-title = Low disk space: { $size } free
system-check-item-disk-missing-affects = Downloading a model or making a working copy may fail. Free some space on the drive that holds the RPGT data folder.
system-check-item-disk-unknown-title = Couldn't check free disk space

# Shared widgets
widgets-language-choose = Choose…
widgets-language-other-placeholder = Other language…
widgets-language-untested-tooltip = This language is outside the tested set.
widgets-model-menu-item-context =
    { $count ->
        [one] { $model } · { $tokens } token
       *[other] { $model } · { $tokens } tokens
    }
widgets-model-menu-item-thinks = { $model } · thinks before answering
widgets-model-menu-item-direct = { $model } · answers directly
widgets-model-menu-item-context-thinks =
    { $count ->
        [one] { $model } · { $tokens } token · thinks before answering
       *[other] { $model } · { $tokens } tokens · thinks before answering
    }
widgets-model-menu-item-context-direct =
    { $count ->
        [one] { $model } · { $tokens } token · answers directly
       *[other] { $model } · { $tokens } tokens · answers directly
    }
widgets-model-menu-item-unlisted = { $model } · not listed by this endpoint
widgets-model-unlisted-default = { $model } is not among what { $endpoint } serves — a run will name one it does serve, and say so in the log
widgets-model-unlisted-custom = { $model } is not among what { $endpoint } serves — a run sends this name exactly as written, and the server will answer it or refuse it
widgets-model-pick-placeholder = pick a model…
widgets-model-empty = nothing listed yet — use List models, or type a name
widgets-model-filter-placeholder =
    { $count ->
        [one] filter { $formatted } model…
       *[other] filter { $formatted } models…
    }
widgets-model-filter-no-matches = no model here contains “{ $query }” — clear the box to see all { $total }
widgets-model-other-placeholder = Other model…
widgets-state-enabled = Enabled
widgets-state-disabled = Disabled

# Game section progress card
game-sections-screen = Screen
game-sections-menus = Menus
game-sections-story = Story
game-sections-other = Other
game-sections-eta-hours = about { $formatted } h
game-sections-eta-minutes = about { $formatted } min
game-sections-short-thousands = { $value }k
game-sections-queued = { $formatted } queued
game-sections-failed = { $formatted } failed
game-sections-queued-and-failed = { $queued_formatted } queued · { $failed_formatted } failed

# Update notice and settings
update-available-title = RPGT { $version } is available
update-available-subtitle = You have { $current }
update-action-install = Install
update-action-later = Later
update-action-whats-new = What's new
update-downloading-title = Downloading RPGT { $version }…
update-downloading-progress = { $received } of { $total } MB
update-downloading-progress-unknown = { $received } MB
update-ready-title = RPGT { $version } is ready
update-ready-subtitle = Restart to finish. Your games, settings and translations stay as they are.
update-ready-subtitle-busy = Restart to finish.
update-action-restart-now = Restart now
update-action-on-next-start = On next start
update-busy-tooltip = Finish or stop the running game and translation first
update-cant-self-update-subtitle = RPGT can't update its own folder here.
update-action-open-download-page = Open download page
settings-updates-check = Check for updates at start-up
