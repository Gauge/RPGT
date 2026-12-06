# RPGT interface strings — zh-Hans: shell.
# Key naming: page-area-thing.

# Shell and status bar
shell-window-title = RPGT（Role Playing Game Translator）
shell-language-clear-error = 无法清除 ui_language。{ $error }
shell-translator-not-configured = 未配置
shell-status-translator = 翻译引擎：{ $translator }
shell-status-return-to-library = 返回游戏库查看进度。

# Native file and folder pickers
picker-game-folder-title = 选择游戏文件夹
picker-gguf-file-title = 选择 GGUF 模型文件
picker-gguf-filter-label = GGUF 模型

# Library panel
library-search-placeholder = ⌕ 搜索
library-refresh-tooltip = 刷新游戏库
library-scanning = 正在扫描…
library-scanning-progress = 正在扫描 { $done }/{ $total }
library-refresh-error = 无法刷新游戏库
library-filter-all = 全部 { $formatted }
library-filter-translated = 已翻译 { $formatted }
library-filter-todo = 未翻译 { $formatted }
library-section-translated = 已翻译  { $formatted }
library-section-todo = 未翻译  { $formatted }
library-section-unsupported = 不支持 · { $formatted }
library-empty-no-matches = 没有匹配的游戏
library-empty-loading = 正在加载游戏…
library-empty-nothing = 这里还没有游戏
library-empty-add-folder = 添加游戏文件夹
library-row-progress-lines =
    { $total ->
       *[other] { $translated } / { $total_formatted } 行
    }

# First-run setup wizard
first-run-language-note = 可以为每个游戏单独更改。
first-run-translator-note = 随时可以在翻译引擎页面更改。
first-run-translator-recommended = 推荐
first-run-translator-model-detail = { $size } · 在 { $device } 上运行
first-run-translator-use-model = 使用此模型
first-run-translator-download-model = 下载适合此电脑的模型
first-run-translator-checking = 正在检查此电脑能运行什么…
first-run-translator-low-memory = 内存不足，无法运行推荐的模型。
first-run-translator-local-service = 在此电脑上运行
first-run-translator-connect-server = 连接到服务器…
first-run-action-back = 上一步
first-run-action-continue = 继续
first-run-action-finish = 完成

# System check, install guide, and notices
system-check-no-proton = 未安装 Proton。要玩 Windows 游戏，请安装带有 Proton 的 Steam，或安装 GE-Proton。
system-check-guide-proton = 如何安装 Proton
system-check-guide-gamescope = 如何安装 Gamescope
system-check-guide-vc-runtime = 如何安装 Visual C++ 运行库
system-check-guide-gpu-driver = 如何更新 GPU 驱动
system-check-guide-disk-space = 如何释放空间
system-check-gamescope-notice = 未安装 Gamescope，因此游戏在普通窗口中启动。
system-check-action-close = 关闭
system-check-action-check-again = 重新检查
system-check-vc-redist-needed = 翻译软件需要 Microsoft Visual C++ 可再发行组件包（x64）。
system-check-vc-redist-body = RPGT 无法自动下载它，因此自托管暂时无法启动本地模型。请从 Microsoft 安装，然后选择“重新检查”。
system-check-vc-redist-still-missing = 仍未找到。请完成安装程序，然后重新检查。
system-check-vc-redist-offline = 此电脑没有网络？请在另一台电脑上下载 vc_redist.x64.exe，复制到这里后运行。安装需要管理员批准。
system-check-vc-redist-download = 从 Microsoft 下载
system-check-open-error = 无法打开 { $target }。{ $error }
system-check-popup-heading = 缺少软件
system-check-popup-summary-play = 安装 Proton 才能在此电脑上玩 Windows 游戏。
system-check-popup-summary-self-host = 自托管需要它才能在此电脑上运行模型。
system-check-popup-dont-show = 不再显示
system-check-guide-heading = 安装指南
system-check-guide-open-full = 打开完整指南
system-check-guide-section-missing = 指南中缺少此部分。
system-check-settings-notify = 缺少时通知
system-check-settings-checked = 检查于 { $time }
system-check-settings-not-checked = 尚未检查。
system-check-item-proton-ok-affects = 可以玩 Windows 游戏。
system-check-item-proton-missing-title = 未安装 Proton
system-check-item-proton-missing-affects = 无法玩 Windows 游戏。
system-check-item-gamescope-missing-title = 未安装 Gamescope
system-check-item-gamescope-missing-affects = 仅在开启 Gamescope 时需要。
system-check-item-vc-ok-title = Visual C++ 运行库
system-check-item-vc-ok-affects = 自托管可以启动本地模型。
system-check-item-vc-missing-title = 翻译软件需要 Microsoft Visual C++ 可再发行组件包（x64）
system-check-item-vc-missing-affects = 自托管无法启动本地模型。
system-check-item-vc-unknown-title = 无法检查 Visual C++ 运行库
system-check-item-vc-unknown-affects = { $reason }。自托管可能无法启动本地模型。
system-check-item-gpu-ok-title = GPU 驱动：{ $gpu } 上的 { $backend }
system-check-item-gpu-ok-affects = 自托管在 GPU 上翻译。
system-check-item-gpu-missing-title = { $gpu } 上没有可供自托管使用的 GPU 驱动
system-check-item-gpu-missing-affects = 自托管将在 CPU 上翻译，速度较慢。更新显卡驱动后即可使用 GPU。
system-check-item-gpu-unknown-title = 未找到 GPU
system-check-item-gpu-unknown-affects = 自托管将使用 CPU（较慢）。
system-check-item-disk-ok-title = 磁盘空间：可用 { $size }
system-check-item-disk-ok-affects = 指 RPGT 数据文件夹所在位置。
system-check-item-disk-missing-title = 磁盘空间不足：可用 { $size }
system-check-item-disk-missing-affects = 下载模型或创建游戏副本可能失败。请在存放 RPGT 数据文件夹的驱动器上释放一些空间。
system-check-item-disk-unknown-title = 无法检查可用磁盘空间

# Shared widgets
widgets-language-choose = 选择…
widgets-language-other-placeholder = 其他语言…
widgets-language-untested-tooltip = 此语言不在已测试的范围内。
widgets-model-menu-item-context =
    { $count ->
       *[other] { $model } · { $tokens } 个 token
    }
widgets-model-menu-item-thinks = { $model } · 先思考再回答
widgets-model-menu-item-direct = { $model } · 直接回答
widgets-model-menu-item-context-thinks =
    { $count ->
       *[other] { $model } · { $tokens } 个 token · 先思考再回答
    }
widgets-model-menu-item-context-direct =
    { $count ->
       *[other] { $model } · { $tokens } 个 token · 直接回答
    }
widgets-model-menu-item-unlisted = { $model } · 不在此服务器的列表中
widgets-model-unlisted-default = { $endpoint } 不提供 { $model }。运行时会改用它提供的模型，并在日志中说明。
widgets-model-unlisted-custom = { $endpoint } 不提供 { $model }。运行时会原样发送此名称，由服务器接受或拒绝。
widgets-model-pick-placeholder = 选择模型…
widgets-model-empty = 尚无列表。请使用“列出模型”，或输入名称。
widgets-model-filter-placeholder =
    { $count ->
       *[other] 筛选 { $formatted } 个模型…
    }
widgets-model-filter-no-matches = 没有包含“{ $query }”的模型。清空输入框可查看全部 { $total } 个。
widgets-model-other-placeholder = 其他模型…
widgets-state-enabled = 已启用
widgets-state-disabled = 已停用

# Game section progress card
game-sections-screen = 画面
game-sections-menus = 菜单
game-sections-story = 剧情
game-sections-other = 其他
game-sections-eta-hours = 约 { $formatted } 小时
game-sections-eta-minutes = 约 { $formatted } 分钟
game-sections-short-thousands = { $value }k
game-sections-queued = { $formatted } 排队中
game-sections-failed = { $formatted } 失败
game-sections-queued-and-failed = { $queued_formatted } 排队中 · { $failed_formatted } 失败

# Update notice and settings
update-available-title = RPGT { $version } 可用
update-available-subtitle = 当前版本：{ $current }
update-action-install = 安装
update-action-later = 稍后
update-action-whats-new = 更新内容
update-downloading-title = 正在下载 RPGT { $version }…
update-downloading-progress = { $received } / { $total } MB
update-downloading-progress-unknown = { $received } MB
update-ready-title = RPGT { $version } 已就绪
update-ready-subtitle = 重启以完成更新。游戏、设置和翻译都会保持不变。
update-ready-subtitle-busy = 重启以完成更新。
update-action-restart-now = 立即重启
update-action-on-next-start = 下次启动时
update-busy-tooltip = 请先完成或停止正在运行的游戏和翻译
update-cant-self-update-subtitle = RPGT 无法在此位置更新自身文件夹。
update-action-open-download-page = 打开下载页
settings-updates-check = 启动时检查更新
