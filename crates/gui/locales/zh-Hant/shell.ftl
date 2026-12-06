# RPGT interface strings — zh-Hant: shell.
# Key naming: page-area-thing.

# Shell and status bar
shell-window-title = RPGT（Role Playing Game Translator）
shell-language-clear-error = 無法清除 ui_language。{ $error }
shell-translator-not-configured = 未設定
shell-status-translator = 翻譯引擎：{ $translator }
shell-status-return-to-library = 回到遊戲庫查看進度。

# Native file and folder pickers
picker-game-folder-title = 選擇遊戲資料夾
picker-gguf-file-title = 選擇 GGUF 模型檔案
picker-gguf-filter-label = GGUF 模型

# Library panel
library-search-placeholder = ⌕ 搜尋
library-refresh-tooltip = 重新整理遊戲庫
library-scanning = 掃描中…
library-scanning-progress = 掃描中 { $done }/{ $total }
library-refresh-error = 無法重新整理遊戲庫
library-filter-all = 全部 { $formatted }
library-filter-translated = 已翻譯 { $formatted }
library-filter-todo = 未翻譯 { $formatted }
library-section-translated = 已翻譯  { $formatted }
library-section-todo = 未翻譯  { $formatted }
library-section-unsupported = 不支援 · { $formatted }
library-empty-no-matches = 沒有符合的遊戲
library-empty-loading = 正在載入遊戲…
library-empty-nothing = 這裡還沒有遊戲
library-empty-add-folder = 新增遊戲資料夾
library-row-progress-lines =
    { $total ->
       *[other] { $translated } / { $total_formatted } 行
    }

# First-run setup wizard
first-run-language-note = 可以為每個遊戲個別變更。
first-run-translator-note = 隨時可以在翻譯引擎頁面變更。
first-run-translator-recommended = 推薦
first-run-translator-model-detail = { $size } · 在 { $device } 上執行
first-run-translator-use-model = 使用此模型
first-run-translator-download-model = 下載適合這台電腦的模型
first-run-translator-checking = 正在檢查這台電腦能執行什麼…
first-run-translator-low-memory = 記憶體不足，無法執行推薦的模型。
first-run-translator-local-service = 在這台電腦上執行
first-run-translator-connect-server = 連線到伺服器…
first-run-action-back = 上一步
first-run-action-continue = 繼續
first-run-action-finish = 完成

# System check, install guide, and notices
system-check-no-proton = 未安裝 Proton。若要玩 Windows 遊戲，請安裝含 Proton 的 Steam，或安裝 GE-Proton。
system-check-guide-proton = 如何安裝 Proton
system-check-guide-gamescope = 如何安裝 Gamescope
system-check-guide-vc-runtime = 如何安裝 Visual C++ 執行階段
system-check-guide-gpu-driver = 如何更新 GPU 驅動程式
system-check-guide-disk-space = 如何釋放空間
system-check-gamescope-notice = 未安裝 Gamescope，因此遊戲以一般視窗啟動。
system-check-action-close = 關閉
system-check-action-check-again = 重新檢查
system-check-vc-redist-needed = 翻譯軟體需要 Microsoft Visual C++ 可轉散發套件（x64）。
system-check-vc-redist-body = RPGT 無法自動下載，因此自行託管暫時無法啟動本機模型。請從 Microsoft 安裝，然後選擇「重新檢查」。
system-check-vc-redist-still-missing = 仍然找不到。請完成安裝程式，然後重新檢查。
system-check-vc-redist-offline = 這台電腦沒有網路？請在另一台電腦下載 vc_redist.x64.exe，複製到這裡後執行。安裝需要系統管理員核准。
system-check-vc-redist-download = 從 Microsoft 下載
system-check-open-error = 無法開啟 { $target }。{ $error }
system-check-popup-heading = 缺少軟體
system-check-popup-summary-play = 安裝 Proton 才能在這台電腦上玩 Windows 遊戲。
system-check-popup-summary-self-host = 自行託管需要它才能在這台電腦上執行模型。
system-check-popup-dont-show = 不再顯示
system-check-guide-heading = 安裝指南
system-check-guide-open-full = 開啟完整指南
system-check-guide-section-missing = 指南缺少這個部分。
system-check-settings-notify = 缺少時通知
system-check-settings-checked = 檢查於 { $time }
system-check-settings-not-checked = 尚未檢查。
system-check-item-proton-ok-affects = 可以玩 Windows 遊戲。
system-check-item-proton-missing-title = 未安裝 Proton
system-check-item-proton-missing-affects = 無法玩 Windows 遊戲。
system-check-item-gamescope-missing-title = 未安裝 Gamescope
system-check-item-gamescope-missing-affects = 只有開啟 Gamescope 時才需要。
system-check-item-vc-ok-title = Visual C++ 執行階段
system-check-item-vc-ok-affects = 自行託管可以啟動本機模型。
system-check-item-vc-missing-title = 翻譯軟體需要 Microsoft Visual C++ 可轉散發套件（x64）
system-check-item-vc-missing-affects = 自行託管無法啟動本機模型。
system-check-item-vc-unknown-title = 無法檢查 Visual C++ 執行階段
system-check-item-vc-unknown-affects = { $reason }。自行託管可能無法啟動本機模型。
system-check-item-gpu-ok-title = GPU 驅動程式：{ $gpu } 上的 { $backend }
system-check-item-gpu-ok-affects = 自行託管在 GPU 上翻譯。
system-check-item-gpu-missing-title = { $gpu } 沒有可供自行託管使用的 GPU 驅動程式
system-check-item-gpu-missing-affects = 自行託管會在 CPU 上翻譯，速度較慢。更新顯示卡驅動程式後即可使用 GPU。
system-check-item-gpu-unknown-title = 找不到 GPU
system-check-item-gpu-unknown-affects = 自行託管將使用 CPU（較慢）。
system-check-item-disk-ok-title = 磁碟空間：可用 { $size }
system-check-item-disk-ok-affects = 位於 RPGT 資料目錄所在的磁碟機。
system-check-item-disk-missing-title = 磁碟空間不足：可用 { $size }
system-check-item-disk-missing-affects = 下載模型或建立遊戲副本可能失敗。請在存放 RPGT 資料目錄的磁碟機上釋放一些空間。
system-check-item-disk-unknown-title = 無法檢查可用磁碟空間

# Shared widgets
widgets-language-choose = 選擇…
widgets-language-other-placeholder = 其他語言…
widgets-language-untested-tooltip = 這個語言不在已測試的範圍內。
widgets-model-menu-item-context =
    { $count ->
       *[other] { $model } · { $tokens } 個 token
    }
widgets-model-menu-item-thinks = { $model } · 先思考再回答
widgets-model-menu-item-direct = { $model } · 直接回答
widgets-model-menu-item-context-thinks =
    { $count ->
       *[other] { $model } · { $tokens } 個 token · 先思考再回答
    }
widgets-model-menu-item-context-direct =
    { $count ->
       *[other] { $model } · { $tokens } 個 token · 直接回答
    }
widgets-model-menu-item-unlisted = { $model } · 不在此伺服器的清單中
widgets-model-unlisted-default = { $endpoint } 不提供 { $model }。執行時會改用它提供的模型，並在記錄中說明。
widgets-model-unlisted-custom = { $endpoint } 不提供 { $model }。執行時會原樣傳送此名稱，由伺服器接受或拒絕。
widgets-model-pick-placeholder = 選擇模型…
widgets-model-empty = 尚無清單。請使用「列出模型」，或輸入名稱。
widgets-model-filter-placeholder =
    { $count ->
       *[other] 篩選 { $formatted } 個模型…
    }
widgets-model-filter-no-matches = 沒有包含「{ $query }」的模型。清空輸入框可查看全部 { $total } 個。
widgets-model-other-placeholder = 其他模型…
widgets-state-enabled = 已啟用
widgets-state-disabled = 已停用

# Game section progress card
game-sections-screen = 畫面
game-sections-menus = 選單
game-sections-story = 劇情
game-sections-other = 其他
game-sections-eta-hours = 約 { $formatted } 小時
game-sections-eta-minutes = 約 { $formatted } 分鐘
game-sections-short-thousands = { $value }k
game-sections-queued = { $formatted } 排隊中
game-sections-failed = { $formatted } 失敗
game-sections-queued-and-failed = { $queued_formatted } 排隊中 · { $failed_formatted } 失敗

# Update notice and settings
update-available-title = RPGT { $version } 可用
update-available-subtitle = 目前版本：{ $current }
update-action-install = 安裝
update-action-later = 稍後
update-action-whats-new = 更新內容
update-downloading-title = 正在下載 RPGT { $version }…
update-downloading-progress = { $received } / { $total } MB
update-downloading-progress-unknown = { $received } MB
update-ready-title = RPGT { $version } 已就緒
update-ready-subtitle = 重新啟動以完成更新。遊戲、設定和翻譯都會保持不變。
update-ready-subtitle-busy = 重新啟動以完成更新。
update-action-restart-now = 立即重新啟動
update-action-on-next-start = 下次啟動時
update-busy-tooltip = 請先完成或停止正在執行的遊戲和翻譯
update-cant-self-update-subtitle = RPGT 無法在此位置更新自身資料夾。
update-action-open-download-page = 開啟下載頁面
settings-updates-check = 啟動時檢查更新
