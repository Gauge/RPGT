# RPGT interface strings — es: shell.
# Key naming: page-area-thing.

# Shell and status bar
shell-window-title = RPGT (Role Playing Game Translator)
shell-language-clear-error = No se pudo borrar ui_language. { $error }
shell-translator-not-configured = Sin configurar
shell-status-translator = Traductor: { $translator }
shell-status-return-to-library = Vuelve a la Biblioteca para ver el progreso.

# Native file and folder pickers
picker-game-folder-title = Elige una carpeta de juego
picker-gguf-file-title = Elige un archivo de modelo GGUF
picker-gguf-filter-label = Modelos GGUF

# Library panel
library-search-placeholder = ⌕ Buscar
library-refresh-tooltip = Actualizar la biblioteca
library-scanning = Analizando…
library-scanning-progress = Analizando { $done }/{ $total }
library-refresh-error = No se pudo actualizar la biblioteca
library-filter-all = Todos { $formatted }
library-filter-translated = Traducidos { $formatted }
library-filter-todo = Sin traducir { $formatted }
library-section-translated = TRADUCIDOS  { $formatted }
library-section-todo = SIN TRADUCIR  { $formatted }
library-section-unsupported = No compatibles · { $formatted }
library-empty-no-matches = Ningún juego coincide
library-empty-loading = Cargando juegos…
library-empty-nothing = No hay nada aquí
library-empty-add-folder = Añadir una carpeta de juegos
library-row-progress-lines =
    { $total ->
        [one] { $translated } / { $total_formatted } línea
       *[other] { $translated } / { $total_formatted } líneas
    }

# First-run setup wizard
first-run-language-note = Puedes cambiarlo en cada juego.
first-run-translator-note = Puedes cambiarlo cuando quieras en la página Traductor.
first-run-translator-recommended = Recomendado
first-run-translator-model-detail = { $size } · funciona en { $device }
first-run-translator-use-model = Usar este modelo
first-run-translator-download-model = Descargar un modelo para este PC
first-run-translator-checking = Comprobando qué puede ejecutar este PC…
first-run-translator-low-memory = No hay memoria suficiente para el modelo recomendado.
first-run-translator-local-service = En ejecución en este PC
first-run-translator-connect-server = Conectar a un servidor…
first-run-action-back = Atrás
first-run-action-continue = Continuar
first-run-action-finish = Terminar

# System check, install guide, and notices
system-check-no-proton = Proton no está instalado. Instala Steam con Proton, o GE-Proton, para jugar a juegos de Windows.
system-check-guide-proton = Cómo instalar Proton
system-check-guide-gamescope = Cómo instalar Gamescope
system-check-guide-vc-runtime = Cómo instalar el runtime de Visual C++
system-check-guide-gpu-driver = Cómo actualizar los controladores de la GPU
system-check-guide-disk-space = Cómo liberar espacio
system-check-gamescope-notice = Gamescope no está instalado, así que el juego se abrió en una ventana normal.
system-check-action-close = Cerrar
system-check-action-check-again = Volver a comprobar
system-check-vc-redist-needed = El software de traducción necesita Microsoft Visual C++ Redistributable (x64).
system-check-vc-redist-body = RPGT no pudo descargarlo por ti, así que Autoalojado aún no puede iniciar modelos locales. Instálalo desde Microsoft y luego elige Volver a comprobar.
system-check-vc-redist-still-missing = Sigue faltando. Termina el instalador y vuelve a comprobar.
system-check-vc-redist-offline = ¿Este PC no tiene internet? Descarga vc_redist.x64.exe en otro PC, cópialo aquí y ejecútalo. La instalación requiere aprobación de administrador.
system-check-vc-redist-download = Descargar de Microsoft
system-check-open-error = No se pudo abrir { $target }. { $error }
system-check-popup-heading = Falta software
system-check-popup-summary-play = Instala Proton para jugar a juegos de Windows en este PC.
system-check-popup-summary-self-host = Autoalojado lo necesita para ejecutar modelos en este PC.
system-check-popup-dont-show = No volver a mostrar
system-check-guide-heading = Guía de instalación
system-check-guide-open-full = Abrir la guía completa
system-check-guide-section-missing = Falta esta sección de la guía.
system-check-settings-notify = Avisar si falta algo
system-check-settings-checked = Comprobado { $time }
system-check-settings-not-checked = Aún no se ha comprobado.
system-check-item-proton-ok-affects = Ejecuta juegos de Windows.
system-check-item-proton-missing-title = Proton no está instalado
system-check-item-proton-missing-affects = No se puede jugar a juegos de Windows.
system-check-item-gamescope-missing-title = Gamescope no está instalado
system-check-item-gamescope-missing-affects = Solo hace falta si Gamescope está activado.
system-check-item-vc-ok-title = Runtime de Visual C++
system-check-item-vc-ok-affects = Autoalojado puede iniciar modelos locales.
system-check-item-vc-missing-title = El software de traducción necesita Microsoft Visual C++ Redistributable (x64)
system-check-item-vc-missing-affects = Autoalojado no puede iniciar modelos locales.
system-check-item-vc-unknown-title = No se pudo comprobar el runtime de Visual C++
system-check-item-vc-unknown-affects = { $reason }. Es posible que Autoalojado no pueda iniciar modelos locales.
system-check-item-gpu-ok-title = Controlador de GPU: { $backend } en { $gpu }
system-check-item-gpu-ok-affects = Autoalojado traduce en la GPU.
system-check-item-gpu-missing-title = No hay controlador de GPU para Autoalojado en { $gpu }
system-check-item-gpu-missing-affects = Autoalojado traduce en la CPU, que es más lenta. Actualizar el controlador gráfico le permite usar la GPU.
system-check-item-gpu-unknown-title = No se encontró ninguna GPU
system-check-item-gpu-unknown-affects = Autoalojado usará la CPU (más lento).
system-check-item-disk-ok-title = Espacio en disco: { $size } libres
system-check-item-disk-ok-affects = En la carpeta de datos de RPGT.
system-check-item-disk-missing-title = Poco espacio en disco: { $size } libres
system-check-item-disk-missing-affects = Descargar un modelo o crear una copia del juego puede fallar. Libera espacio en la unidad donde está la carpeta de datos de RPGT.
system-check-item-disk-unknown-title = No se pudo comprobar el espacio libre en disco

# Shared widgets
widgets-language-choose = Elegir…
widgets-language-other-placeholder = Otro idioma…
widgets-language-untested-tooltip = Este idioma no está entre los probados.
widgets-model-menu-item-context =
    { $count ->
        [one] { $model } · { $tokens } token
       *[other] { $model } · { $tokens } tokens
    }
widgets-model-menu-item-thinks = { $model } · razona antes de responder
widgets-model-menu-item-direct = { $model } · responde directamente
widgets-model-menu-item-context-thinks =
    { $count ->
        [one] { $model } · { $tokens } token · razona antes de responder
       *[other] { $model } · { $tokens } tokens · razona antes de responder
    }
widgets-model-menu-item-context-direct =
    { $count ->
        [one] { $model } · { $tokens } token · responde directamente
       *[other] { $model } · { $tokens } tokens · responde directamente
    }
widgets-model-menu-item-unlisted = { $model } · este servidor no lo incluye
widgets-model-unlisted-default = { $model } no está entre los modelos que ofrece { $endpoint }: la ejecución usará uno que sí ofrezca y lo indicará en el registro
widgets-model-unlisted-custom = { $model } no está entre los modelos que ofrece { $endpoint }: la ejecución enviará este nombre tal cual y el servidor lo aceptará o lo rechazará
widgets-model-pick-placeholder = elige un modelo…
widgets-model-empty = aún no hay nada en la lista: usa Listar modelos o escribe un nombre
widgets-model-filter-placeholder =
    { $count ->
        [one] filtrar { $formatted } modelo…
       *[other] filtrar { $formatted } modelos…
    }
widgets-model-filter-no-matches = ningún modelo contiene “{ $query }”: vacía el cuadro para ver los { $total }
widgets-model-other-placeholder = Otro modelo…
widgets-state-enabled = Activado
widgets-state-disabled = Desactivado

# Game section progress card
game-sections-screen = Pantalla
game-sections-menus = Menús
game-sections-story = Historia
game-sections-other = Otros
game-sections-eta-hours = unas { $formatted } h
game-sections-eta-minutes = unos { $formatted } min
game-sections-short-thousands = { $value } k
game-sections-queued = { $formatted } en cola
game-sections-failed = { $formatted } fallidas
game-sections-queued-and-failed = { $queued_formatted } en cola · { $failed_formatted } fallidas

# Update notice and settings
update-available-title = RPGT { $version } está disponible
update-available-subtitle = Tienes { $current }
update-action-install = Instalar
update-action-later = Más tarde
update-action-whats-new = Novedades
update-downloading-title = Descargando RPGT { $version }…
update-downloading-progress = { $received } de { $total } MB
update-downloading-progress-unknown = { $received } MB
update-ready-title = RPGT { $version } está listo
update-ready-subtitle = Reinicia para terminar. Tus juegos, ajustes y traducciones siguen igual.
update-ready-subtitle-busy = Reinicia para terminar.
update-action-restart-now = Reiniciar ahora
update-action-on-next-start = Al próximo inicio
update-busy-tooltip = Termina o detén primero el juego y la traducción en curso
update-cant-self-update-subtitle = RPGT no puede actualizar su propia carpeta aquí.
update-action-open-download-page = Abrir página de descarga
settings-updates-check = Buscar actualizaciones al iniciar
