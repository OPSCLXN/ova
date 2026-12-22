# Ova

Plateforme de communication **native terminal**, cross-platform **Windows + Linux** :
chat texte, partage d'images/fichiers, lecture vidéo, voix temps réel, vidéo & partage d'écran.
Client TUI + serveur maison, écrits en **Rust**.

- Architecture & feuille de route complètes : **[`docs/PLAN.md`](docs/PLAN.md)**
- Journal de décisions (ADR) : **[`docs/DECISIONS.md`](docs/DECISIONS.md)**
- Principe : on écrit nous-mêmes le cœur (terminal, rendu, protocole, transport) ;
  on s'appuie sur des libs éprouvées pour les codecs, la crypto, les APIs OS et le runtime async.
- Rendu média à **dégradation gracieuse** : HD (kitty/sixel) si le terminal le permet,
  demi-blocs universels sinon — jamais bloquant, avec une ligne d'état de compatibilité.

## Statut

**M0 — Fondation terminal : livré.** ([compte-rendu](docs/M0.md))
**M1 — Images HD : livré.** ([compte-rendu](docs/M1.md))

Le workspace (10 crates), la CI Windows+Linux et le cœur terminal sont en place :
raw mode (termios / console Windows), parseur d'entrée VT, renderer double-buffer + damage
(Synchronized Output, zéro alloc par frame), détection de capacités. Côté image : encodeurs
**kitty / sixel / iTerm2** (sélection automatique selon le palier) en plus des demi-blocs,
avec probe de la taille de cellule derrière l'écran alternatif.
Prochaine étape : **M2 — Comptes & chat privé** (`ova-auth`, `ova-proto`, `ova-net`, `ova-server`).

## Lancer la démo

```sh
cargo run -p ova-client        # binaire « ova »
```

- Dans un **vrai terminal** : plein écran, image de démo à la **meilleure qualité possible**
  (kitty/sixel/iTerm2, sinon demi-blocs truecolor), bandeau de compatibilité si besoin,
  **ligne d'état** permanente. Quitter : `q` / `Échap` / `Ctrl-C` (le terminal est restauré
  proprement, même en cas de panique).
- Dans un **pipe / la CI** (pas de TTY) : rapport de capacités + aperçu ASCII, puis sortie.
  Pour voir la HD, utilisez kitty ou WezTerm (cf. `PLAN.md` §15).

## Développement

```sh
cargo test  --workspace --all-features                       # tests (unitaires + golden)
cargo clippy --workspace --all-targets --all-features -- -D warnings
cargo fmt   --all --check
cargo deny  check                                            # CVE / licences / doublons
cargo bench -p ova-term                                      # benches renderer + input + encode
```

Toolchain épinglée dans `rust-toolchain.toml`. La CI (`.github/workflows/ci.yml`) rejoue
fmt + clippy + build + test sur **Linux et Windows**, un build **musl**, et `cargo-deny`.

## Organisation

```
crates/
  ova-core    primitives partagées (géométrie, couleur, erreurs)
  ova-term    cœur terminal : raw mode, input VT, renderer, capacités, encodeurs image
  ova-ui      layout & widgets (M1 : thème, bandeau, ligne d'état, place_image)
  ova-client  client TUI (M1 : démo images HD ; binaire « ova »)
  ova-media ova-proto ova-net ova-auth ova-store ova-server   (stubs, cf. PLAN.md §13)
```
