# Ova

Écrire, s'appeler, se montrer des images, des vidéos ou son écran, **sans quitter le
terminal**. Un programme pour Windows et Linux, un petit serveur que vous tenez chez vous,
et rien d'autre : pas de navigateur, pas de compte chez quelqu'un.

![Une conversation dans Ova](docs/images/salon.png)

- **Des messages** à une personne, à un groupe, ou dans des serveurs avec leurs salons,
  leurs rôles et leurs permissions. Réponses, modifications, mentions, mise en forme,
  non-lus.
- **Des fichiers** jusqu'à la taille choisie par le serveur. Les images s'affichent dans la
  conversation, les vidéos et les sons se lisent sur place.
- **Des appels** à deux ou à plusieurs, avec la voix, la caméra et le partage d'écran.
  L'écho et les bruits sont effacés.
- **Tout au clavier.** `Ctrl+K` cherche tout, `F1` montre toutes les touches. La souris ne
  sert à rien.
- **Votre terminal suffit.** Dans kitty, WezTerm, Konsole, foot, xterm ou Windows Terminal,
  les images et les films sont de vraies images. Ailleurs, elles sont faites de blocs
  colorés, et tout le reste est pareil.

## Installer

Les programmes sont sur la [page des versions](https://github.com/OPSCLXN/ova/releases/latest).
Il n'y a qu'un fichier, et rien à installer avec.

**Linux**

    mkdir -p ~/.local/bin
    curl -fLo ~/.local/bin/ova https://github.com/OPSCLXN/ova/releases/latest/download/ova-linux-x86_64
    chmod +x ~/.local/bin/ova
    ova

Si `ova` n'est pas trouvé, ouvrez une nouvelle session, ou lancez `~/.local/bin/ova`. Sur
Alpine et les systèmes d'avant 2019, prenez `ova-linux-x86_64-statique`.

**Windows 10 et 11** — téléchargez
[`ova-windows-x86_64.exe`](https://github.com/OPSCLXN/ova/releases/latest/download/ova-windows-x86_64.exe),
renommez-le `ova.exe` et ouvrez-le, de préférence dans Windows Terminal. Windows peut
prévenir qu'il ne connaît pas ce programme : « Informations complémentaires », puis
« Exécuter quand même ».

Ensuite, Ova propose lui-même les nouvelles versions, quand vous le lancez. Elles sont
refusées si elles ne sont pas signées par ses auteurs.

## Commencer

1. Lancez `ova`, ou `ova "ova://…"` avec le lien qu'on vous a donné.
2. Créez un compte. S'il vous demande de vérifier l'empreinte du serveur, comparez-la avec
   celle que vous donne la personne qui le tient.
3. `Ctrl+K`, puis tapez ce que vous cherchez : une personne, un salon, « créer un
   serveur », « réglages »…

| | |
|---|---|
| `Ctrl+K` | chercher une commande, une conversation, une personne |
| `F1` | toutes les touches |
| `Ctrl+Z` | aller aux messages, en haut |
| `Ctrl+Q` | aller aux conversations, à gauche |
| `Ctrl+S` | aller écrire, en bas |
| `Ctrl+D` | aller aux membres, à droite |
| `Ctrl+N` | conversation non lue suivante |
| `↑` puis `Espace` | choisir un message, et ce qu'on peut en faire |
| `Ctrl+O` | joindre un fichier ; ou collez son chemin, ou glissez-le dans la fenêtre |
| `F8` | appeler, rejoindre l'appel, raccrocher |
| `F5` `F6` `F7` | micro, caméra, écran |
| `Ctrl+A` | quitter |

Toutes les touches se changent. Les réglages sont décrits dans
[docs/CONFIG.md](docs/CONFIG.md).

![Un appel, avec un écran partagé](docs/images/appel.png)

**Pour lire tous les formats de vidéo**, installez aussi
[ffmpeg](https://ffmpeg.org/download.html). Sans lui, Ova lit déjà les MP4 et MOV en H.264,
et presque tous les sons.

## Tenir un serveur

Un ordinateur allumé, un port ouvert en UDP, et une commande :

    curl -fLO https://github.com/OPSCLXN/ova/releases/latest/download/installer-serveur.sh
    sudo sh installer-serveur.sh

Tout est dans [docs/SERVEUR.md](docs/SERVEUR.md) : Docker, e-mails, sauvegardes, mises à
jour.

## Vie privée

- Tout ce qui circule est chiffré entre vous et le serveur (QUIC, TLS 1.3), et le serveur
  est reconnu à son empreinte. Les clés sont échangées d'une façon qu'un ordinateur
  quantique ne saurait pas défaire plus tard.
- **Ce n'est pas du chiffrement de bout en bout** : la personne qui tient le serveur peut
  lire ce qui y est écrit. Choisissez un serveur tenu par quelqu'un de confiance, ou le
  vôtre.
- Les mots de passe sont gardés sous forme d'empreintes Argon2id. La double
  authentification est possible (TOTP).
- Rien n'est mesuré, et rien n'est envoyé ailleurs qu'à votre serveur. Une seule exception,
  qu'on peut arrêter : quand il s'ouvre, puis une fois par jour, Ova regarde si une
  nouvelle version est parue.

## Construire

Il faut [Rust](https://rustup.rs), un compilateur C++, et `nasm` pour des vidéos plus
rapides.

    cargo run --release -p ova-client                  # le client
    cargo run --release -p ova-server                  # un serveur, dans ./ova-state

    cargo test --workspace
    cargo clippy --workspace --all-targets --all-features -- -D warnings

Tout cela prend environ 5 Go, dans `target`. `cargo clean --profile dev` en rend
l'essentiel ; `cargo clean` effacerait aussi les programmes de `target/paquets`.

`dist/paquets.sh` construit les programmes à distribuer, et
[docs/PUBLIER.md](docs/PUBLIER.md) explique comment publier une version.

| | |
|---|---|
| `ova-core` | formes, couleurs, erreurs |
| `ova-term` | le terminal : clavier, texte, images (kitty, iTerm2, sixel, blocs) |
| `ova-ui` | les éléments de l'interface |
| `ova-media` | voix, films, lecture des fichiers, micros, caméras, écrans |
| `ova-proto` | ce que se disent client et serveur |
| `ova-net` | leur connexion, et les mises à jour |
| `ova-auth` | mots de passe et double authentification |
| `ova-store` | les fichiers du serveur, gardés une seule fois |
| `ova-server` | le serveur |
| `ova-client` | l'application |

Pour comprendre les choix : [docs/PLAN.md](docs/PLAN.md) pour l'architecture,
[docs/DECISIONS.md](docs/DECISIONS.md) pour les décisions et leurs raisons, et
[docs/V1.md](docs/V1.md) pour ce qui est fait, et ce qui a été vérifié ou non.

Le H.264 des appels et des vidéos passe par [OpenH264](https://www.openh264.org) de Cisco,
compilé dans le programme. Ce format est couvert par des brevets dans certains pays : à
vérifier avant une distribution commerciale.
