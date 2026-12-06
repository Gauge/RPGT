# RPGT interface strings — ru: shell.
# Key naming: page-area-thing.

# Shell and status bar
shell-window-title = RPGT (Role Playing Game Translator)
shell-language-clear-error = Не удалось сбросить ui_language. { $error }
shell-translator-not-configured = Не настроен
shell-status-translator = Переводчик: { $translator }
shell-status-return-to-library = Прогресс виден в библиотеке.

# Native file and folder pickers
picker-game-folder-title = Выберите папку с игрой
picker-gguf-file-title = Выберите файл модели GGUF
picker-gguf-filter-label = Модели GGUF

# Library panel
library-search-placeholder = ⌕ Поиск
library-refresh-tooltip = Обновить библиотеку
library-scanning = Сканирование…
library-scanning-progress = Сканирование { $done }/{ $total }
library-refresh-error = Не удалось обновить библиотеку
library-filter-all = Все { $formatted }
library-filter-translated = Переведённые { $formatted }
library-filter-todo = Непереведённые { $formatted }
library-section-translated = ПЕРЕВЕДЁННЫЕ  { $formatted }
library-section-todo = НЕПЕРЕВЕДЁННЫЕ  { $formatted }
library-section-unsupported = Не поддерживаются · { $formatted }
library-empty-no-matches = Подходящих игр нет
library-empty-loading = Загрузка игр…
library-empty-nothing = Здесь пока пусто
library-empty-add-folder = Добавить папку с играми
library-row-progress-lines =
    { $total ->
        [one] { $translated } / { $total_formatted } строка
        [few] { $translated } / { $total_formatted } строки
        [many] { $translated } / { $total_formatted } строк
       *[other] { $translated } / { $total_formatted } строки
    }

# First-run setup wizard
first-run-language-note = Можно изменить для каждой игры.
first-run-translator-note = Можно изменить в любой момент на странице «Переводчик».
first-run-translator-recommended = Рекомендуется
first-run-translator-model-detail = { $size } · работает на { $device }
first-run-translator-use-model = Использовать эту модель
first-run-translator-download-model = Скачать модель для этого ПК
first-run-translator-checking = Проверяем, что может запустить этот ПК…
first-run-translator-low-memory = Недостаточно памяти для рекомендуемой модели.
first-run-translator-local-service = Работает на этом ПК
first-run-translator-connect-server = Подключиться к серверу…
first-run-action-back = Назад
first-run-action-continue = Далее
first-run-action-finish = Готово

# System check, install guide, and notices
system-check-no-proton = Proton не установлен. Чтобы играть в игры для Windows, установите Steam с Proton или GE-Proton.
system-check-guide-proton = Как установить Proton
system-check-guide-gamescope = Как установить Gamescope
system-check-guide-vc-runtime = Как установить среду выполнения Visual C++
system-check-guide-gpu-driver = Как обновить драйверы GPU
system-check-guide-disk-space = Как освободить место
system-check-gamescope-notice = Gamescope не установлен, поэтому игра запустилась в обычном окне.
system-check-action-close = Закрыть
system-check-action-check-again = Проверить снова
system-check-vc-redist-needed = Программе перевода нужен Microsoft Visual C++ Redistributable (x64).
system-check-vc-redist-body = RPGT не удалось скачать его автоматически, поэтому Встроенный пока не может запускать локальные модели. Установите его с сайта Microsoft и нажмите «Проверить снова».
system-check-vc-redist-still-missing = По-прежнему не найден. Завершите установку и проверьте снова.
system-check-vc-redist-offline = На этом ПК нет интернета? Скачайте vc_redist.x64.exe на другом ПК, скопируйте сюда и запустите. Для установки нужны права администратора.
system-check-vc-redist-download = Скачать с сайта Microsoft
system-check-open-error = Не удалось открыть { $target }. { $error }
system-check-popup-heading = Не хватает программ
system-check-popup-summary-play = Установите Proton, чтобы играть в игры для Windows на этом ПК.
system-check-popup-summary-self-host = Он нужен режиму «Встроенный» для запуска моделей на этом ПК.
system-check-popup-dont-show = Больше не показывать
system-check-guide-heading = Руководство по установке
system-check-guide-open-full = Открыть полное руководство
system-check-guide-section-missing = Этот раздел руководства отсутствует.
system-check-settings-notify = Уведомлять при отсутствии
system-check-settings-checked = Проверено { $time }
system-check-settings-not-checked = Ещё не проверено.
system-check-item-proton-ok-affects = Запускает игры для Windows.
system-check-item-proton-missing-title = Proton не установлен
system-check-item-proton-missing-affects = Игры для Windows запустить нельзя.
system-check-item-gamescope-missing-title = Gamescope не установлен
system-check-item-gamescope-missing-affects = Нужен, только если Gamescope включён.
system-check-item-vc-ok-title = Среда выполнения Visual C++
system-check-item-vc-ok-affects = Встроенный может запускать локальные модели.
system-check-item-vc-missing-title = Программе перевода нужен Microsoft Visual C++ Redistributable (x64)
system-check-item-vc-missing-affects = Встроенный не может запускать локальные модели.
system-check-item-vc-unknown-title = Не удалось проверить среду выполнения Visual C++
system-check-item-vc-unknown-affects = { $reason }. Встроенный может не запустить локальные модели.
system-check-item-gpu-ok-title = Драйвер GPU: { $backend } на { $gpu }
system-check-item-gpu-ok-affects = Встроенный переводит на GPU.
system-check-item-gpu-missing-title = Нет драйвера GPU для режима «Встроенный» на { $gpu }
system-check-item-gpu-missing-affects = Встроенный переводит на CPU, это медленнее. После обновления графического драйвера можно будет использовать GPU.
system-check-item-gpu-unknown-title = GPU не найден
system-check-item-gpu-unknown-affects = Режим «Встроенный» будет использовать CPU (медленнее).
system-check-item-disk-ok-title = Место на диске: свободно { $size }
system-check-item-disk-ok-affects = В папке данных RPGT.
system-check-item-disk-missing-title = Мало места на диске: свободно { $size }
system-check-item-disk-missing-affects = Скачивание модели или создание копии игры может не удаться. Освободите место на диске с папкой данных RPGT.
system-check-item-disk-unknown-title = Не удалось проверить свободное место на диске

# Shared widgets
widgets-language-choose = Выбрать…
widgets-language-other-placeholder = Другой язык…
widgets-language-untested-tooltip = Этот язык не входит в число проверенных.
widgets-model-menu-item-context =
    { $count ->
        [one] { $model } · { $tokens } токен
        [few] { $model } · { $tokens } токена
        [many] { $model } · { $tokens } токенов
       *[other] { $model } · { $tokens } токена
    }
widgets-model-menu-item-thinks = { $model } · рассуждает перед ответом
widgets-model-menu-item-direct = { $model } · отвечает сразу
widgets-model-menu-item-context-thinks =
    { $count ->
        [one] { $model } · { $tokens } токен · рассуждает перед ответом
        [few] { $model } · { $tokens } токена · рассуждает перед ответом
        [many] { $model } · { $tokens } токенов · рассуждает перед ответом
       *[other] { $model } · { $tokens } токена · рассуждает перед ответом
    }
widgets-model-menu-item-context-direct =
    { $count ->
        [one] { $model } · { $tokens } токен · отвечает сразу
        [few] { $model } · { $tokens } токена · отвечает сразу
        [many] { $model } · { $tokens } токенов · отвечает сразу
       *[other] { $model } · { $tokens } токена · отвечает сразу
    }
widgets-model-menu-item-unlisted = { $model } · нет в списке этого сервера
widgets-model-unlisted-default = { $model } нет среди моделей, которые предоставляет { $endpoint }: при запуске будет выбрана доступная модель, и это попадёт в журнал
widgets-model-unlisted-custom = { $model } нет среди моделей, которые предоставляет { $endpoint }: при запуске это имя будет отправлено как есть, а сервер примет его или отклонит
widgets-model-pick-placeholder = выберите модель…
widgets-model-empty = список пока пуст: нажмите «Получить список моделей» или введите имя
widgets-model-filter-placeholder =
    { $count ->
        [one] фильтр по { $formatted } модели…
        [few] фильтр по { $formatted } моделям…
        [many] фильтр по { $formatted } моделям…
       *[other] фильтр по { $formatted } модели…
    }
widgets-model-filter-no-matches = ни одна модель не содержит «{ $query }»: очистите поле, чтобы увидеть все ({ $total })
widgets-model-other-placeholder = Другая модель…
widgets-state-enabled = Включено
widgets-state-disabled = Выключено

# Game section progress card
game-sections-screen = Экран
game-sections-menus = Меню
game-sections-story = Сюжет
game-sections-other = Прочее
game-sections-eta-hours = около { $formatted } ч
game-sections-eta-minutes = около { $formatted } мин
game-sections-short-thousands = { $value } тыс.
game-sections-queued = в очереди: { $formatted }
game-sections-failed = с ошибкой: { $formatted }
game-sections-queued-and-failed = в очереди: { $queued_formatted } · с ошибкой: { $failed_formatted }

# Update notice and settings
update-available-title = Доступен RPGT { $version }
update-available-subtitle = Установлена версия { $current }
update-action-install = Установить
update-action-later = Позже
update-action-whats-new = Что нового
update-downloading-title = Загрузка RPGT { $version }…
update-downloading-progress = { $received } из { $total } МБ
update-downloading-progress-unknown = { $received } МБ
update-ready-title = RPGT { $version } готов
update-ready-subtitle = Перезапустите для завершения. Ваши игры, настройки и переводы останутся на месте.
update-ready-subtitle-busy = Перезапустите для завершения.
update-action-restart-now = Перезапустить сейчас
update-action-on-next-start = При следующем запуске
update-busy-tooltip = Сначала завершите или остановите запущенную игру и перевод
update-cant-self-update-subtitle = RPGT не может обновить свою папку здесь.
update-action-open-download-page = Открыть страницу загрузки
settings-updates-check = Проверять обновления при запуске
