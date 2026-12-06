# RPGT interface strings — ko: shell.
# Key naming: page-area-thing.

# Shell and status bar
shell-window-title = RPGT (Role Playing Game Translator)
shell-language-clear-error = ui_language를 지울 수 없습니다. { $error }
shell-translator-not-configured = 설정되지 않음
shell-status-translator = 번역 엔진: { $translator }
shell-status-return-to-library = 진행 상황은 라이브러리에서 볼 수 있습니다.

# Native file and folder pickers
picker-game-folder-title = 게임 폴더 선택
picker-gguf-file-title = GGUF 모델 파일 선택
picker-gguf-filter-label = GGUF 모델

# Library panel
library-search-placeholder = ⌕ 검색
library-refresh-tooltip = 라이브러리 새로 고침
library-scanning = 검사 중…
library-scanning-progress = 검사 중 { $done }/{ $total }
library-refresh-error = 라이브러리를 새로 고칠 수 없습니다
library-filter-all = 전체 { $formatted }
library-filter-translated = 번역됨 { $formatted }
library-filter-todo = 번역 안 됨 { $formatted }
library-section-translated = 번역됨  { $formatted }
library-section-todo = 번역 안 됨  { $formatted }
library-section-unsupported = 지원 안 됨 · { $formatted }
library-empty-no-matches = 일치하는 게임이 없습니다
library-empty-loading = 게임을 불러오는 중…
library-empty-nothing = 게임이 없습니다
library-empty-add-folder = 게임 폴더 추가
library-row-progress-lines =
    { $total ->
       *[other] { $translated } / { $total_formatted }줄
    }

# First-run setup wizard
first-run-language-note = 게임마다 바꿀 수 있습니다.
first-run-translator-note = 번역 엔진 페이지에서 언제든지 바꿀 수 있습니다.
first-run-translator-recommended = 추천
first-run-translator-model-detail = { $size } · { $device }에서 실행
first-run-translator-use-model = 이 모델 사용
first-run-translator-download-model = 이 PC에 맞는 모델 다운로드
first-run-translator-checking = 이 PC에서 실행할 수 있는 것을 확인하는 중…
first-run-translator-low-memory = 추천 모델을 실행하기에 메모리가 부족합니다.
first-run-translator-local-service = 이 PC에서 실행 중
first-run-translator-connect-server = 서버에 연결…
first-run-action-back = 뒤로
first-run-action-continue = 계속
first-run-action-finish = 완료

# System check, install guide, and notices
system-check-no-proton = Proton이 설치되어 있지 않습니다. Windows 게임을 플레이하려면 Proton이 포함된 Steam 또는 GE-Proton을 설치하세요.
system-check-guide-proton = Proton 설치 방법
system-check-guide-gamescope = Gamescope 설치 방법
system-check-guide-vc-runtime = Visual C++ 런타임 설치 방법
system-check-guide-gpu-driver = GPU 드라이버 업데이트 방법
system-check-guide-disk-space = 공간 확보 방법
system-check-gamescope-notice = Gamescope가 설치되어 있지 않아 게임이 일반 창에서 시작되었습니다.
system-check-action-close = 닫기
system-check-action-check-again = 다시 확인
system-check-vc-redist-needed = 번역 소프트웨어에는 Microsoft Visual C++ 재배포 가능 패키지(x64)가 필요합니다.
system-check-vc-redist-body = RPGT가 자동으로 다운로드하지 못해 셀프 호스트가 아직 로컬 모델을 시작할 수 없습니다. Microsoft에서 설치한 다음 다시 확인을 선택하세요.
system-check-vc-redist-still-missing = 아직 없습니다. 설치 프로그램을 끝까지 진행한 다음 다시 확인하세요.
system-check-vc-redist-offline = 이 PC가 인터넷에 연결되어 있지 않습니까? 다른 PC에서 vc_redist.x64.exe를 다운로드하여 이 PC로 복사한 뒤 실행하세요. 설치하려면 관리자 승인이 필요합니다.
system-check-vc-redist-download = Microsoft에서 다운로드
system-check-open-error = { $target }을(를) 열 수 없습니다. { $error }
system-check-popup-heading = 누락된 소프트웨어
system-check-popup-summary-play = 이 PC에서 Windows 게임을 플레이하려면 Proton을 설치하세요.
system-check-popup-summary-self-host = 셀프 호스트가 이 PC에서 모델을 실행하려면 필요합니다.
system-check-popup-dont-show = 다시 표시하지 않기
system-check-guide-heading = 설치 안내
system-check-guide-open-full = 전체 안내 열기
system-check-guide-section-missing = 안내의 이 부분이 없습니다.
system-check-settings-notify = 누락 시 알림
system-check-settings-checked = { $time }에 확인함
system-check-settings-not-checked = 아직 확인하지 않았습니다.
system-check-item-proton-ok-affects = Windows 게임을 플레이할 수 있습니다.
system-check-item-proton-missing-title = Proton이 설치되어 있지 않습니다
system-check-item-proton-missing-affects = Windows 게임을 플레이할 수 없습니다.
system-check-item-gamescope-missing-title = Gamescope가 설치되어 있지 않습니다
system-check-item-gamescope-missing-affects = Gamescope를 켠 경우에만 필요합니다.
system-check-item-vc-ok-title = Visual C++ 런타임
system-check-item-vc-ok-affects = 셀프 호스트가 로컬 모델을 시작할 수 있습니다.
system-check-item-vc-missing-title = 번역 소프트웨어에는 Microsoft Visual C++ 재배포 가능 패키지(x64)가 필요합니다
system-check-item-vc-missing-affects = 셀프 호스트가 로컬 모델을 시작할 수 없습니다.
system-check-item-vc-unknown-title = Visual C++ 런타임을 확인할 수 없습니다
system-check-item-vc-unknown-affects = { $reason }. 셀프 호스트가 로컬 모델을 시작하지 못할 수 있습니다.
system-check-item-gpu-ok-title = GPU 드라이버: { $gpu }의 { $backend }
system-check-item-gpu-ok-affects = 셀프 호스트가 GPU로 번역합니다.
system-check-item-gpu-missing-title = { $gpu }에 셀프 호스트용 GPU 드라이버가 없습니다
system-check-item-gpu-missing-affects = 셀프 호스트가 CPU로 번역하므로 더 느립니다. 그래픽 드라이버를 업데이트하면 GPU를 사용할 수 있습니다.
system-check-item-gpu-unknown-title = GPU를 찾을 수 없습니다
system-check-item-gpu-unknown-affects = 셀프 호스트가 CPU를 사용합니다(더 느림).
system-check-item-disk-ok-title = 디스크 공간: { $size } 남음
system-check-item-disk-ok-affects = RPGT 데이터 폴더 기준입니다.
system-check-item-disk-missing-title = 디스크 공간 부족: { $size } 남음
system-check-item-disk-missing-affects = 모델 다운로드나 게임 사본 만들기가 실패할 수 있습니다. RPGT 데이터 폴더가 있는 드라이브의 공간을 확보하세요.
system-check-item-disk-unknown-title = 남은 디스크 공간을 확인할 수 없습니다

# Shared widgets
widgets-language-choose = 선택…
widgets-language-other-placeholder = 다른 언어…
widgets-language-untested-tooltip = 이 언어는 테스트한 언어에 포함되지 않습니다.
widgets-model-menu-item-context =
    { $count ->
       *[other] { $model } · { $tokens }토큰
    }
widgets-model-menu-item-thinks = { $model } · 답하기 전에 추론함
widgets-model-menu-item-direct = { $model } · 바로 답함
widgets-model-menu-item-context-thinks =
    { $count ->
       *[other] { $model } · { $tokens }토큰 · 답하기 전에 추론함
    }
widgets-model-menu-item-context-direct =
    { $count ->
       *[other] { $model } · { $tokens }토큰 · 바로 답함
    }
widgets-model-menu-item-unlisted = { $model } · 이 서버 목록에 없음
widgets-model-unlisted-default = { $model }은(는) { $endpoint }에서 제공하는 모델이 아닙니다. 실행 시 제공되는 모델을 대신 지정하고 로그에 그 사실을 기록합니다.
widgets-model-unlisted-custom = { $model }은(는) { $endpoint }에서 제공하는 모델이 아닙니다. 실행 시 이 이름을 그대로 보내며, 서버가 응답하거나 거부합니다.
widgets-model-pick-placeholder = 모델 선택…
widgets-model-empty = 아직 목록이 없습니다. 모델 목록 가져오기를 사용하거나 이름을 입력하세요.
widgets-model-filter-placeholder =
    { $count ->
       *[other] 모델 { $formatted }개 필터…
    }
widgets-model-filter-no-matches = “{ $query }”이(가) 포함된 모델이 없습니다. 입력란을 비우면 { $total }개 모두 표시됩니다.
widgets-model-other-placeholder = 다른 모델…
widgets-state-enabled = 켜짐
widgets-state-disabled = 꺼짐

# Game section progress card
game-sections-screen = 화면
game-sections-menus = 메뉴
game-sections-story = 스토리
game-sections-other = 기타
game-sections-eta-hours = 약 { $formatted }시간
game-sections-eta-minutes = 약 { $formatted }분
game-sections-short-thousands = { $value }k
game-sections-queued = 대기 중 { $formatted }
game-sections-failed = 실패 { $formatted }
game-sections-queued-and-failed = 대기 중 { $queued_formatted } · 실패 { $failed_formatted }

# Update notice and settings
update-available-title = RPGT { $version }을(를) 사용할 수 있습니다
update-available-subtitle = 현재 버전: { $current }
update-action-install = 설치
update-action-later = 나중에
update-action-whats-new = 변경 사항
update-downloading-title = RPGT { $version } 다운로드 중…
update-downloading-progress = { $received } / { $total } MB
update-downloading-progress-unknown = { $received } MB
update-ready-title = RPGT { $version } 준비 완료
update-ready-subtitle = 완료하려면 다시 시작합니다. 게임, 설정 및 번역은 그대로 유지됩니다.
update-ready-subtitle-busy = 완료하려면 다시 시작합니다.
update-action-restart-now = 지금 다시 시작
update-action-on-next-start = 다음 시작 시
update-busy-tooltip = 실행 중인 게임과 번역을 먼저 완료하거나 중지하세요
update-cant-self-update-subtitle = 여기서는 RPGT 폴더를 직접 업데이트할 수 없습니다.
update-action-open-download-page = 다운로드 페이지 열기
settings-updates-check = 시작 시 업데이트 확인
