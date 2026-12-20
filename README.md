# Ova

Plateforme de communication **native terminal**, cross-platform **Windows + Linux** :
chat texte, partage d'images/fichiers, lecture vidéo, voix temps réel, vidéo & partage d'écran.
Client TUI + serveur maison, écrits en **Rust**.

- Architecture & feuille de route complètes : **[`docs/PLAN.md`](docs/PLAN.md)**
- Principe : on écrit nous-mêmes le cœur (terminal, rendu, protocole, transport) ;
  on s'appuie sur des libs éprouvées pour les codecs, la crypto, les APIs OS et le runtime async.
- Rendu média à **dégradation gracieuse** : HD (kitty/sixel) si le terminal le permet,
  demi-blocs universels sinon — jamais bloquant, avec une ligne d'état de compatibilité.

Statut : **M0 (fondation terminal)** à démarrer.
