# RPGT interface strings — fr: shell.
# Key naming: page-area-thing.

# Shell and status bar
shell-window-title = RPGT (Role Playing Game Translator)
shell-language-clear-error = Impossible d'effacer ui_language. { $error }
shell-translator-not-configured = Non configuré
shell-status-translator = Traducteur : { $translator }
shell-status-return-to-library = Revenez à la Bibliothèque pour voir la progression.

# Native file and folder pickers
picker-game-folder-title = Choisir un dossier de jeu
picker-gguf-file-title = Choisir un fichier de modèle GGUF
picker-gguf-filter-label = Modèles GGUF

# Library panel
library-search-placeholder = ⌕ Rechercher
library-refresh-tooltip = Actualiser la bibliothèque
library-scanning = Analyse…
library-scanning-progress = Analyse { $done }/{ $total }
library-refresh-error = Impossible d'actualiser la bibliothèque
library-filter-all = Tous { $formatted }
library-filter-translated = Traduits { $formatted }
library-filter-todo = Non traduits { $formatted }
library-section-translated = TRADUITS  { $formatted }
library-section-todo = NON TRADUITS  { $formatted }
library-section-unsupported = Non pris en charge · { $formatted }
library-empty-no-matches = Aucun jeu correspondant
library-empty-loading = Chargement des jeux…
library-empty-nothing = Rien ici
library-empty-add-folder = Ajouter un dossier de jeux
library-row-progress-lines =
    { $total ->
        [one] { $translated } / { $total_formatted } ligne
       *[other] { $translated } / { $total_formatted } lignes
    }

# First-run setup wizard
first-run-language-note = Modifiable pour chaque jeu.
first-run-translator-note = Modifiable à tout moment sur la page Traducteur.
first-run-translator-recommended = Recommandé
first-run-translator-model-detail = { $size } · fonctionne sur { $device }
first-run-translator-use-model = Utiliser ce modèle
first-run-translator-download-model = Télécharger un modèle pour ce PC
first-run-translator-checking = Vérification de ce que ce PC peut exécuter…
first-run-translator-low-memory = Mémoire insuffisante pour le modèle recommandé.
first-run-translator-local-service = Exécuté sur ce PC
first-run-translator-connect-server = Se connecter à un serveur…
first-run-action-back = Retour
first-run-action-continue = Continuer
first-run-action-finish = Terminer

# System check, install guide, and notices
system-check-no-proton = Proton n'est pas installé. Installez Steam avec Proton, ou GE-Proton, pour jouer aux jeux Windows.
system-check-guide-proton = Comment installer Proton
system-check-guide-gamescope = Comment installer Gamescope
system-check-guide-vc-runtime = Comment installer le runtime Visual C++
system-check-guide-gpu-driver = Comment mettre à jour les pilotes GPU
system-check-guide-disk-space = Comment libérer de l'espace
system-check-gamescope-notice = Gamescope n'est pas installé, le jeu s'est donc lancé dans une fenêtre normale.
system-check-action-close = Fermer
system-check-action-check-again = Vérifier à nouveau
system-check-vc-redist-needed = Le logiciel de traduction a besoin de Microsoft Visual C++ Redistributable (x64).
system-check-vc-redist-body = RPGT n'a pas pu le télécharger pour vous, donc Auto-hébergé ne peut pas encore lancer de modèles locaux. Installez-le depuis Microsoft, puis choisissez Vérifier à nouveau.
system-check-vc-redist-still-missing = Toujours absent. Terminez l'installation, puis vérifiez à nouveau.
system-check-vc-redist-offline = Pas d'Internet sur ce PC ? Téléchargez vc_redist.x64.exe sur un autre PC, copiez-le ici et exécutez-le. L'installation nécessite l'accord d'un administrateur.
system-check-vc-redist-download = Télécharger depuis Microsoft
system-check-open-error = Impossible d'ouvrir { $target }. { $error }
system-check-popup-heading = Logiciel manquant
system-check-popup-summary-play = Installez Proton pour jouer aux jeux Windows sur ce PC.
system-check-popup-summary-self-host = Auto-hébergé en a besoin pour exécuter des modèles sur ce PC.
system-check-popup-dont-show = Ne plus afficher
system-check-guide-heading = Guide d'installation
system-check-guide-open-full = Ouvrir le guide complet
system-check-guide-section-missing = Cette section du guide est manquante.
system-check-settings-notify = Prévenir en cas d'absence
system-check-settings-checked = Vérifié { $time }
system-check-settings-not-checked = Pas encore vérifié.
system-check-item-proton-ok-affects = Lance les jeux Windows.
system-check-item-proton-missing-title = Proton n'est pas installé
system-check-item-proton-missing-affects = Impossible de jouer aux jeux Windows.
system-check-item-gamescope-missing-title = Gamescope n'est pas installé
system-check-item-gamescope-missing-affects = Nécessaire uniquement si Gamescope est activé.
system-check-item-vc-ok-title = Runtime Visual C++
system-check-item-vc-ok-affects = Auto-hébergé peut lancer des modèles locaux.
system-check-item-vc-missing-title = Le logiciel de traduction a besoin de Microsoft Visual C++ Redistributable (x64)
system-check-item-vc-missing-affects = Auto-hébergé ne peut pas lancer de modèles locaux.
system-check-item-vc-unknown-title = Impossible de vérifier le runtime Visual C++
system-check-item-vc-unknown-affects = { $reason }. Auto-hébergé risque de ne pas pouvoir lancer de modèles locaux.
system-check-item-gpu-ok-title = Pilote GPU : { $backend } sur { $gpu }
system-check-item-gpu-ok-affects = Auto-hébergé traduit sur le GPU.
system-check-item-gpu-missing-title = Aucun pilote GPU pour Auto-hébergé sur { $gpu }
system-check-item-gpu-missing-affects = Auto-hébergé traduit sur le CPU, ce qui est plus lent. Mettre à jour le pilote graphique lui permet d'utiliser le GPU.
system-check-item-gpu-unknown-title = Aucun GPU trouvé
system-check-item-gpu-unknown-affects = Auto-hébergé utilisera le CPU (plus lent).
system-check-item-disk-ok-title = Espace disque : { $size } libres
system-check-item-disk-ok-affects = Dans le dossier de données de RPGT.
system-check-item-disk-missing-title = Espace disque faible : { $size } libres
system-check-item-disk-missing-affects = Le téléchargement d'un modèle ou la création d'une copie du jeu peut échouer. Libérez de l'espace sur le disque qui contient le dossier de données de RPGT.
system-check-item-disk-unknown-title = Impossible de vérifier l'espace disque libre

# Shared widgets
widgets-language-choose = Choisir…
widgets-language-other-placeholder = Autre langue…
widgets-language-untested-tooltip = Cette langue ne fait pas partie des langues testées.
widgets-model-menu-item-context =
    { $count ->
        [one] { $model } · { $tokens } jeton
       *[other] { $model } · { $tokens } jetons
    }
widgets-model-menu-item-thinks = { $model } · réfléchit avant de répondre
widgets-model-menu-item-direct = { $model } · répond directement
widgets-model-menu-item-context-thinks =
    { $count ->
        [one] { $model } · { $tokens } jeton · réfléchit avant de répondre
       *[other] { $model } · { $tokens } jetons · réfléchit avant de répondre
    }
widgets-model-menu-item-context-direct =
    { $count ->
        [one] { $model } · { $tokens } jeton · répond directement
       *[other] { $model } · { $tokens } jetons · répond directement
    }
widgets-model-menu-item-unlisted = { $model } · non listé par ce serveur
widgets-model-unlisted-default = { $model } ne fait pas partie des modèles proposés par { $endpoint } : l'exécution en utilisera un qu'il propose et l'indiquera dans le journal
widgets-model-unlisted-custom = { $model } ne fait pas partie des modèles proposés par { $endpoint } : l'exécution envoie ce nom tel quel, et le serveur l'acceptera ou le refusera
widgets-model-pick-placeholder = choisir un modèle…
widgets-model-empty = rien dans la liste pour l'instant : utilisez Lister les modèles ou saisissez un nom
widgets-model-filter-placeholder =
    { $count ->
        [one] filtrer { $formatted } modèle…
       *[other] filtrer { $formatted } modèles…
    }
widgets-model-filter-no-matches = aucun modèle ne contient « { $query } » : videz le champ pour voir les { $total }
widgets-model-other-placeholder = Autre modèle…
widgets-state-enabled = Activé
widgets-state-disabled = Désactivé

# Game section progress card
game-sections-screen = Écran
game-sections-menus = Menus
game-sections-story = Histoire
game-sections-other = Autres
game-sections-eta-hours = environ { $formatted } h
game-sections-eta-minutes = environ { $formatted } min
game-sections-short-thousands = { $value } k
game-sections-queued = { $formatted } en attente
game-sections-failed = { $formatted } en échec
game-sections-queued-and-failed = { $queued_formatted } en attente · { $failed_formatted } en échec

# Update notice and settings
update-available-title = RPGT { $version } est disponible
update-available-subtitle = Vous avez { $current }
update-action-install = Installer
update-action-later = Plus tard
update-action-whats-new = Nouveautés
update-downloading-title = Téléchargement de RPGT { $version }…
update-downloading-progress = { $received } sur { $total } Mo
update-downloading-progress-unknown = { $received } Mo
update-ready-title = RPGT { $version } est prêt
update-ready-subtitle = Redémarrez pour terminer. Vos jeux, paramètres et traductions restent tels quels.
update-ready-subtitle-busy = Redémarrez pour terminer.
update-action-restart-now = Redémarrer maintenant
update-action-on-next-start = Au prochain démarrage
update-busy-tooltip = Terminez ou arrêtez d'abord le jeu et la traduction en cours
update-cant-self-update-subtitle = RPGT ne peut pas mettre à jour son propre dossier ici.
update-action-open-download-page = Ouvrir la page de téléchargement
settings-updates-check = Rechercher des mises à jour au démarrage
