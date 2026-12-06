# RPGT interface strings — pt-BR: shell.
# Key naming: page-area-thing.

# Shell and status bar
shell-window-title = RPGT (Role Playing Game Translator)
shell-language-clear-error = Não foi possível limpar ui_language. { $error }
shell-translator-not-configured = Não configurado
shell-status-translator = Tradutor: { $translator }
shell-status-return-to-library = Volte à Biblioteca para ver o progresso.

# Native file and folder pickers
picker-game-folder-title = Escolha uma pasta de jogo
picker-gguf-file-title = Escolha um arquivo de modelo GGUF
picker-gguf-filter-label = Modelos GGUF

# Library panel
library-search-placeholder = ⌕ Pesquisar
library-refresh-tooltip = Atualizar a biblioteca
library-scanning = Verificando…
library-scanning-progress = Verificando { $done }/{ $total }
library-refresh-error = Não foi possível atualizar a biblioteca
library-filter-all = Todos { $formatted }
library-filter-translated = Traduzidos { $formatted }
library-filter-todo = Não traduzidos { $formatted }
library-section-translated = TRADUZIDOS  { $formatted }
library-section-todo = NÃO TRADUZIDOS  { $formatted }
library-section-unsupported = Sem suporte · { $formatted }
library-empty-no-matches = Nenhum jogo corresponde
library-empty-loading = Carregando jogos…
library-empty-nothing = Nada aqui
library-empty-add-folder = Adicionar uma pasta de jogos
library-row-progress-lines =
    { $total ->
        [one] { $translated } / { $total_formatted } linha
       *[other] { $translated } / { $total_formatted } linhas
    }

# First-run setup wizard
first-run-language-note = Você pode mudar isso em cada jogo.
first-run-translator-note = Você pode mudar isso a qualquer momento na página Tradutor.
first-run-translator-recommended = Recomendado
first-run-translator-model-detail = { $size } · roda em { $device }
first-run-translator-use-model = Usar este modelo
first-run-translator-download-model = Baixar um modelo para este PC
first-run-translator-checking = Verificando o que este PC consegue rodar…
first-run-translator-low-memory = Não há memória suficiente para o modelo recomendado.
first-run-translator-local-service = Rodando neste PC
first-run-translator-connect-server = Conectar a um servidor…
first-run-action-back = Voltar
first-run-action-continue = Continuar
first-run-action-finish = Concluir

# System check, install guide, and notices
system-check-no-proton = O Proton não está instalado. Instale a Steam com Proton, ou o GE-Proton, para jogar jogos de Windows.
system-check-guide-proton = Como instalar o Proton
system-check-guide-gamescope = Como instalar o Gamescope
system-check-guide-vc-runtime = Como instalar o runtime do Visual C++
system-check-guide-gpu-driver = Como atualizar os drivers da GPU
system-check-guide-disk-space = Como liberar espaço
system-check-gamescope-notice = O Gamescope não está instalado, então o jogo abriu em uma janela normal.
system-check-action-close = Fechar
system-check-action-check-again = Verificar de novo
system-check-vc-redist-needed = O software de tradução precisa do Microsoft Visual C++ Redistributable (x64).
system-check-vc-redist-body = O RPGT não conseguiu baixá-lo para você, então o Auto-hospedado ainda não consegue iniciar modelos locais. Instale-o pela Microsoft e depois escolha Verificar de novo.
system-check-vc-redist-still-missing = Ainda está faltando. Conclua o instalador e verifique de novo.
system-check-vc-redist-offline = Este PC está sem internet? Baixe o vc_redist.x64.exe em outro PC, copie-o para cá e execute-o. A instalação precisa de aprovação de administrador.
system-check-vc-redist-download = Baixar da Microsoft
system-check-open-error = Não foi possível abrir { $target }. { $error }
system-check-popup-heading = Software ausente
system-check-popup-summary-play = Instale o Proton para jogar jogos de Windows neste PC.
system-check-popup-summary-self-host = O Auto-hospedado precisa disso para rodar modelos neste PC.
system-check-popup-dont-show = Não mostrar de novo
system-check-guide-heading = Guia de instalação
system-check-guide-open-full = Abrir o guia completo
system-check-guide-section-missing = Esta seção do guia está faltando.
system-check-settings-notify = Avisar quando faltar algo
system-check-settings-checked = Verificado { $time }
system-check-settings-not-checked = Ainda não verificado.
system-check-item-proton-ok-affects = Roda jogos de Windows.
system-check-item-proton-missing-title = O Proton não está instalado
system-check-item-proton-missing-affects = Não é possível jogar jogos de Windows.
system-check-item-gamescope-missing-title = O Gamescope não está instalado
system-check-item-gamescope-missing-affects = Só é necessário se o Gamescope estiver ativado.
system-check-item-vc-ok-title = Runtime do Visual C++
system-check-item-vc-ok-affects = O Auto-hospedado pode iniciar modelos locais.
system-check-item-vc-missing-title = O software de tradução precisa do Microsoft Visual C++ Redistributable (x64)
system-check-item-vc-missing-affects = O Auto-hospedado não consegue iniciar modelos locais.
system-check-item-vc-unknown-title = Não foi possível verificar o runtime do Visual C++
system-check-item-vc-unknown-affects = { $reason }. O Auto-hospedado talvez não consiga iniciar modelos locais.
system-check-item-gpu-ok-title = Driver da GPU: { $backend } em { $gpu }
system-check-item-gpu-ok-affects = O Auto-hospedado traduz na GPU.
system-check-item-gpu-missing-title = Nenhum driver de GPU para o Auto-hospedado em { $gpu }
system-check-item-gpu-missing-affects = O Auto-hospedado traduz na CPU, que é mais lenta. Atualizar o driver de vídeo permite usar a GPU.
system-check-item-gpu-unknown-title = Nenhuma GPU encontrada
system-check-item-gpu-unknown-affects = O Auto-hospedado usará a CPU (mais lento).
system-check-item-disk-ok-title = Espaço em disco: { $size } livres
system-check-item-disk-ok-affects = Na pasta de dados do RPGT.
system-check-item-disk-missing-title = Pouco espaço em disco: { $size } livres
system-check-item-disk-missing-affects = Baixar um modelo ou criar uma cópia do jogo pode falhar. Libere espaço na unidade onde fica a pasta de dados do RPGT.
system-check-item-disk-unknown-title = Não foi possível verificar o espaço livre em disco

# Shared widgets
widgets-language-choose = Escolher…
widgets-language-other-placeholder = Outro idioma…
widgets-language-untested-tooltip = Este idioma está fora do conjunto testado.
widgets-model-menu-item-context =
    { $count ->
        [one] { $model } · { $tokens } token
       *[other] { $model } · { $tokens } tokens
    }
widgets-model-menu-item-thinks = { $model } · raciocina antes de responder
widgets-model-menu-item-direct = { $model } · responde direto
widgets-model-menu-item-context-thinks =
    { $count ->
        [one] { $model } · { $tokens } token · raciocina antes de responder
       *[other] { $model } · { $tokens } tokens · raciocina antes de responder
    }
widgets-model-menu-item-context-direct =
    { $count ->
        [one] { $model } · { $tokens } token · responde direto
       *[other] { $model } · { $tokens } tokens · responde direto
    }
widgets-model-menu-item-unlisted = { $model } · não listado por este servidor
widgets-model-unlisted-default = { $model } não está entre os modelos que { $endpoint } oferece: a execução vai usar um que ele ofereça e informar isso no log
widgets-model-unlisted-custom = { $model } não está entre os modelos que { $endpoint } oferece: a execução envia este nome exatamente como escrito, e o servidor vai aceitá-lo ou recusá-lo
widgets-model-pick-placeholder = escolha um modelo…
widgets-model-empty = nada listado ainda: use Listar modelos ou digite um nome
widgets-model-filter-placeholder =
    { $count ->
        [one] filtrar { $formatted } modelo…
       *[other] filtrar { $formatted } modelos…
    }
widgets-model-filter-no-matches = nenhum modelo contém “{ $query }”: limpe o campo para ver todos os { $total }
widgets-model-other-placeholder = Outro modelo…
widgets-state-enabled = Ativado
widgets-state-disabled = Desativado

# Game section progress card
game-sections-screen = Tela
game-sections-menus = Menus
game-sections-story = História
game-sections-other = Outros
game-sections-eta-hours = cerca de { $formatted } h
game-sections-eta-minutes = cerca de { $formatted } min
game-sections-short-thousands = { $value } mil
game-sections-queued = { $formatted } na fila
game-sections-failed = { $formatted } com falha
game-sections-queued-and-failed = { $queued_formatted } na fila · { $failed_formatted } com falha

# Update notice and settings
update-available-title = RPGT { $version } está disponível
update-available-subtitle = Você tem { $current }
update-action-install = Instalar
update-action-later = Depois
update-action-whats-new = Novidades
update-downloading-title = Baixando RPGT { $version }…
update-downloading-progress = { $received } de { $total } MB
update-downloading-progress-unknown = { $received } MB
update-ready-title = RPGT { $version } está pronto
update-ready-subtitle = Reinicie para concluir. Seus jogos, configurações e traduções permanecem como estão.
update-ready-subtitle-busy = Reinicie para concluir.
update-action-restart-now = Reiniciar agora
update-action-on-next-start = Na próxima inicialização
update-busy-tooltip = Conclua ou pare o jogo e a tradução em andamento primeiro
update-cant-self-update-subtitle = O RPGT não pode atualizar sua própria pasta aqui.
update-action-open-download-page = Abrir página de download
settings-updates-check = Verificar atualizações ao iniciar
