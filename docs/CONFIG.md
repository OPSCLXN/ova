# Réglages du client

Tout se règle **dans Ova**, au clavier : `Ctrl+K` puis « réglages » (thème,
images, notifications, son, caméra) ou « touches ». Ce que vous y changez est
écrit dans un fichier **TOML** que vous pouvez aussi modifier à la main : Ova ne
touche qu'aux valeurs changées, vos commentaires et l'ordre des lignes restent.

`ova fichiers` dit où sont les fichiers sur votre machine :

| Fichier | Linux | Windows |
|---|---|---|
| Réglages | `~/.config/ova/config.toml` | `%APPDATA%\ova\config.toml` |
| Mémoire (serveurs connus, sessions) | `~/.local/share/ova/etat.toml` | `%LOCALAPPDATA%\ova\etat.toml` |
| Images déjà reçues | `~/.cache/ova` | `%LOCALAPPDATA%\ova` |
| Fichiers enregistrés | dossier « Téléchargements » | dossier « Téléchargements » |

`etat.toml` contient vos sessions ouvertes : il n'est lisible que par vous, ne le
partagez pas. Le dossier des images peut être effacé à tout moment ; Ova n'y
garde que les 200 Mo les plus récents, et le vide quand vous vous déconnectez de
votre compte.

## Exemple complet

Toutes les lignes sont facultatives ; voici les valeurs par défaut. Une valeur
qui n'a pas de sens est refusée au démarrage, avec l'explication.

```toml
# Serveur proposé la première fois : une adresse, ou un lien ova://… complet
# (qui contient aussi l'empreinte du serveur).
server = "82.66.160.4:24454"

theme = "sombre"            # sombre, clair, contraste
images = "auto"             # auto, aucune, blocs, sixel, iterm2, kitty
previews = true             # montrer les images reçues sans qu'on le demande
notifications = "bureau"    # bureau, cloche, aucune
notification_text = true    # dire dans la notification ce qui est écrit
downloads = ""              # dossier des fichiers enregistrés ; vide : l'habituel
updates = true              # proposer les nouvelles versions d'Ova

[audio]
input = ""                  # micro ; vide : celui du système
output = ""                 # sortie ; vide : celle du système
volume = 100                # volume des autres, en %
gain = 100                  # volume de votre micro, en %
gate = true                 # ne rien envoyer pendant vos silences
echo = true                 # effacer l'écho de vos haut-parleurs
noise = true                # effacer les bruits autour de vous
level = true                # garder votre voix à un niveau égal

[video]
camera = ""                 # caméra ; vide : la première
quality = "normale"         # ce que vous montrez : econome, normale, haute
mirror = true               # vous voir comme dans un miroir (vous seulement)

[keys]
quit = "ctrl+a"
```

## Images

Avec `auto`, Ova demande au terminal ce qu'il sait faire et prend le mieux :
protocole de kitty, puis d'iTerm2, puis sixel, puis demi-blocs colorés (`▀`), qui
marchent partout où il y a des couleurs. Sans rien de tout cela, Ova reste
utilisable : les images se présentent comme des fichiers, qu'on peut enregistrer.
Ce que montre votre terminal est écrit à la fin de l'aide (`F1`).

## Touches

Un accord s'écrit `ctrl+k`, `alt+haut`, `maj+tab`, `f5`… Les noms français
(`entrée`, `échap`, `haut`, `bas`, `gauche`, `droite`, `début`, `fin`, `pgpréc`,
`pgsuiv`, `espace`, `suppr`) et anglais sont compris. Donner une touche à une
action la retire à celle qui l'avait.

| Action | Par défaut | Rôle |
|---|---|---|
| `help` | `f1` | Aide : toutes les touches |
| `palette` | `ctrl+k` | Chercher une commande, une conversation, une personne |
| `next-panel` | `tab` | Zone suivante |
| `prev-panel` | `shift+tab` | Zone précédente |
| `focus-messages` | `ctrl+z` | Aller aux messages |
| `focus-sidebar` | `ctrl+q` | Aller aux conversations |
| `focus-composer` | `ctrl+s` | Aller écrire un message |
| `focus-members` | `ctrl+d` | Aller aux membres |
| `next-chat` | `alt+down` | Conversation suivante |
| `prev-chat` | `alt+up` | Conversation précédente |
| `next-unread` | `ctrl+n` | Conversation non lue suivante |
| `scroll-up` | `pageup` | Remonter dans les messages |
| `scroll-down` | `pagedown` | Redescendre dans les messages |
| `attach` | `ctrl+o` | Joindre un fichier |
| `toggle-sidebar` | `f2` | Afficher ou masquer les conversations |
| `toggle-members` | `f3` | Afficher ou masquer les membres |
| `toggle-call-view` | `f4` | Passer des messages à l'appel et inversement |
| `toggle-mute` | `f5` | Couper ou rouvrir le micro |
| `toggle-camera` | `f6` | Partager la caméra ou arrêter |
| `toggle-screen` | `f7` | Partager l'écran ou arrêter |
| `toggle-call` | `f8` | Appeler, rejoindre l'appel ou raccrocher |
| `toggle-deafen` | `f9` | Couper ou rétablir le son |
| `quit` | `ctrl+a` | Quitter Ova |

Sur un clavier français, `ctrl` avec Z, Q, S et D forme une croix disposée comme l'écran :
les messages en haut, les conversations à gauche, ce que vous écrivez en bas, les membres à
droite. Une colonne masquée se montre le temps d'y aller. En écrivant, on annule donc avec
`alt+z`, et on refait avec `alt+y`.

Certaines combinaisons n'existent pas dans un terminal, parce qu'elles y sont la
même chose qu'une autre touche : `ctrl+i` (Tab), `ctrl+m` (Entrée), `ctrl+h`
(Retour arrière), `ctrl+[` (Échap). Ova les refuse en l'expliquant.

Les touches des menus et des listes (↑ ↓, Entrée, Échap, Espace, la lettre
affichée devant chaque choix) ne se règlent pas ; `F1` les montre toutes.

## Mises à jour

À chaque lancement, Ova regarde si une nouvelle version est parue, et vous propose aussitôt
de l'installer. `Entrée` accepte, `Échap` remet au prochain lancement. Si vous faites déjà
autre chose, la question s'efface d'elle-même : vos touches vont où elles seraient allées
sans elle. `Ctrl+K`, « Mettre Ova à jour » le permet à tout moment. Une fois la nouvelle
version installée, Ova redémarre quand vous le voulez, et vous restez connecté.

Une version n'est installée que si elle est signée par les auteurs d'Ova, plus récente
que la vôtre, et si elle démarre sur votre ordinateur. Pour le savoir, Ova demande deux
petits fichiers en HTTPS là où les versions sont publiées, sans rien dire de vous : quand
il s'ouvre, puis une fois par jour s'il reste ouvert. `updates = false` arrête cette
vérification ; « Mettre Ova à jour » marche encore.

Sans ouvrir Ova : `ova maj`. S'il est installé dans un dossier du système, il faut
les droits d'administration (`sudo ova maj`).

## Variables d'environnement

| Variable | Effet |
|---|---|
| `OVA_HOME=dossier` | tout garder dans ce dossier : clé USB, essais, deux comptes à la fois |
| `OVA_LOG=fichier` | y noter ce qui se passe, pour comprendre un problème ; ni les messages ni les mots de passe n'y figurent |
| `OVA_UPDATE_URL=lieu` | chercher les nouvelles versions ailleurs : une adresse `https://`, ou un dossier. Leur signature est vérifiée de la même façon |
