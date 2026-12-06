# RPGT interface strings — ja: shell.
# Key naming: page-area-thing.

# Shell and status bar
shell-window-title = RPGT（Role Playing Game Translator）
shell-language-clear-error = ui_language を解除できませんでした。{ $error }
shell-translator-not-configured = 未設定
shell-status-translator = 翻訳エンジン：{ $translator }
shell-status-return-to-library = 進捗はライブラリで確認できます。

# Native file and folder pickers
picker-game-folder-title = ゲームフォルダーを選択
picker-gguf-file-title = GGUF モデルファイルを選択
picker-gguf-filter-label = GGUF モデル

# Library panel
library-search-placeholder = ⌕ 検索
library-refresh-tooltip = ライブラリを更新
library-scanning = スキャン中…
library-scanning-progress = スキャン中 { $done }/{ $total }
library-refresh-error = ライブラリを更新できませんでした
library-filter-all = すべて { $formatted }
library-filter-translated = 翻訳済み { $formatted }
library-filter-todo = 未翻訳 { $formatted }
library-section-translated = 翻訳済み  { $formatted }
library-section-todo = 未翻訳  { $formatted }
library-section-unsupported = 非対応 · { $formatted }
library-empty-no-matches = 一致するゲームはありません
library-empty-loading = ゲームを読み込み中…
library-empty-nothing = ゲームがありません
library-empty-add-folder = ゲームフォルダーを追加
library-row-progress-lines =
    { $total ->
       *[other] { $translated } / { $total_formatted } 行
    }

# First-run setup wizard
first-run-language-note = ゲームごとに変更できます。
first-run-translator-note = 翻訳エンジンのページでいつでも変更できます。
first-run-translator-recommended = おすすめ
first-run-translator-model-detail = { $size } · { $device } で動作
first-run-translator-use-model = このモデルを使う
first-run-translator-download-model = この PC 向けのモデルをダウンロード
first-run-translator-checking = この PC で動かせるものを確認しています…
first-run-translator-low-memory = おすすめのモデルにはメモリが足りません。
first-run-translator-local-service = この PC で実行中
first-run-translator-connect-server = サーバーに接続…
first-run-action-back = 戻る
first-run-action-continue = 次へ
first-run-action-finish = 完了

# System check, install guide, and notices
system-check-no-proton = Proton がインストールされていません。Windows 用のゲームをプレイするには、Proton 付きの Steam か GE-Proton をインストールしてください。
system-check-guide-proton = Proton のインストール方法
system-check-guide-gamescope = Gamescope のインストール方法
system-check-guide-vc-runtime = Visual C++ ランタイムのインストール方法
system-check-guide-gpu-driver = GPU ドライバーの更新方法
system-check-guide-disk-space = 空き容量を増やす方法
system-check-gamescope-notice = Gamescope がインストールされていないため、ゲームは通常のウィンドウで起動しました。
system-check-action-close = 閉じる
system-check-action-check-again = 再確認
system-check-vc-redist-needed = 翻訳ソフトウェアには Microsoft Visual C++ 再頒布可能パッケージ（x64）が必要です。
system-check-vc-redist-body = RPGT が自動でダウンロードできなかったため、セルフホストはまだローカルモデルを起動できません。Microsoft からインストールしてから「再確認」を選んでください。
system-check-vc-redist-still-missing = まだ見つかりません。インストーラーを最後まで実行してから、もう一度確認してください。
system-check-vc-redist-offline = この PC がインターネットにつながっていない場合は、別の PC で vc_redist.x64.exe をダウンロードし、ここにコピーして実行してください。インストールには管理者の承認が必要です。
system-check-vc-redist-download = Microsoft からダウンロード
system-check-open-error = { $target } を開けませんでした。{ $error }
system-check-popup-heading = 不足しているソフトウェア
system-check-popup-summary-play = この PC で Windows 用のゲームをプレイするには Proton をインストールしてください。
system-check-popup-summary-self-host = この PC でセルフホストがモデルを動かすために必要です。
system-check-popup-dont-show = 今後表示しない
system-check-guide-heading = インストールガイド
system-check-guide-open-full = ガイド全体を開く
system-check-guide-section-missing = ガイドのこのセクションが見つかりません。
system-check-settings-notify = 不足時に通知
system-check-settings-checked = { $time } に確認
system-check-settings-not-checked = まだ確認していません。
system-check-item-proton-ok-affects = Windows 用のゲームをプレイできます。
system-check-item-proton-missing-title = Proton がインストールされていません
system-check-item-proton-missing-affects = Windows 用のゲームをプレイできません。
system-check-item-gamescope-missing-title = Gamescope がインストールされていません
system-check-item-gamescope-missing-affects = Gamescope をオンにした場合にのみ必要です。
system-check-item-vc-ok-title = Visual C++ ランタイム
system-check-item-vc-ok-affects = セルフホストでローカルモデルを起動できます。
system-check-item-vc-missing-title = 翻訳ソフトウェアには Microsoft Visual C++ 再頒布可能パッケージ（x64）が必要です
system-check-item-vc-missing-affects = セルフホストでローカルモデルを起動できません。
system-check-item-vc-unknown-title = Visual C++ ランタイムを確認できませんでした
system-check-item-vc-unknown-affects = { $reason }。セルフホストでローカルモデルを起動できない可能性があります。
system-check-item-gpu-ok-title = GPU ドライバー：{ $gpu } で { $backend }
system-check-item-gpu-ok-affects = セルフホストは GPU で翻訳します。
system-check-item-gpu-missing-title = { $gpu } にセルフホスト用の GPU ドライバーがありません
system-check-item-gpu-missing-affects = セルフホストは CPU で翻訳するため、速度が遅くなります。グラフィックドライバーを更新すると GPU を使えるようになります。
system-check-item-gpu-unknown-title = GPU が見つかりません
system-check-item-gpu-unknown-affects = セルフホストは CPU を使います（低速）。
system-check-item-disk-ok-title = ディスク容量：空き { $size }
system-check-item-disk-ok-affects = RPGT のデータフォルダー内。
system-check-item-disk-missing-title = ディスクの空き容量が不足しています：空き { $size }
system-check-item-disk-missing-affects = モデルのダウンロードやゲームのコピーの作成に失敗する可能性があります。RPGT のデータフォルダーがあるドライブの空き容量を増やしてください。
system-check-item-disk-unknown-title = ディスクの空き容量を確認できませんでした

# Shared widgets
widgets-language-choose = 選択…
widgets-language-other-placeholder = その他の言語…
widgets-language-untested-tooltip = この言語はテスト済みの言語に含まれていません。
widgets-model-menu-item-context =
    { $count ->
       *[other] { $model } · { $tokens } トークン
    }
widgets-model-menu-item-thinks = { $model } · 回答前に思考する
widgets-model-menu-item-direct = { $model } · すぐに回答する
widgets-model-menu-item-context-thinks =
    { $count ->
       *[other] { $model } · { $tokens } トークン · 回答前に思考する
    }
widgets-model-menu-item-context-direct =
    { $count ->
       *[other] { $model } · { $tokens } トークン · すぐに回答する
    }
widgets-model-menu-item-unlisted = { $model } · このサーバーの一覧にありません
widgets-model-unlisted-default = { $model } は { $endpoint } が提供するモデルに含まれていません。実行時には提供されているモデルが使われ、そのことがログに記録されます。
widgets-model-unlisted-custom = { $model } は { $endpoint } が提供するモデルに含まれていません。実行時にはこの名前がそのまま送信され、サーバーが応答するか拒否します。
widgets-model-pick-placeholder = モデルを選択…
widgets-model-empty = まだ一覧がありません。「モデル一覧を取得」を使うか、名前を入力してください。
widgets-model-filter-placeholder =
    { $count ->
       *[other] { $formatted } 個のモデルを絞り込み…
    }
widgets-model-filter-no-matches = 「{ $query }」を含むモデルはありません。入力を消すと全 { $total } 個を表示します。
widgets-model-other-placeholder = その他のモデル…
widgets-state-enabled = 有効
widgets-state-disabled = 無効

# Game section progress card
game-sections-screen = 画面
game-sections-menus = メニュー
game-sections-story = ストーリー
game-sections-other = その他
game-sections-eta-hours = 約 { $formatted } 時間
game-sections-eta-minutes = 約 { $formatted } 分
game-sections-short-thousands = { $value }k
game-sections-queued = 待機中 { $formatted }
game-sections-failed = 失敗 { $formatted }
game-sections-queued-and-failed = 待機中 { $queued_formatted } · 失敗 { $failed_formatted }

# Update notice and settings
update-available-title = RPGT { $version } が利用可能です
update-available-subtitle = 現在のバージョン: { $current }
update-action-install = インストール
update-action-later = 後で
update-action-whats-new = 更新内容
update-downloading-title = RPGT { $version } をダウンロード中…
update-downloading-progress = { $received } / { $total } MB
update-downloading-progress-unknown = { $received } MB
update-ready-title = RPGT { $version } の準備ができました
update-ready-subtitle = 再起動して完了します。ゲーム、設定、翻訳はそのまま残ります。
update-ready-subtitle-busy = 再起動して完了します。
update-action-restart-now = 今すぐ再起動
update-action-on-next-start = 次回起動時
update-busy-tooltip = 実行中のゲームと翻訳を先に終了または停止してください
update-cant-self-update-subtitle = この場所では RPGT のフォルダーを更新できません。
update-action-open-download-page = ダウンロードページを開く
settings-updates-check = 起動時に更新を確認
