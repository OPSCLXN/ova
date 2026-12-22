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
**M2 — Comptes, transport & messagerie directe : livré.** ([compte-rendu](docs/M2.md))
**M3 — Serveurs, rôles, DM de groupe & fichiers (CAS) : livré.** ([compte-rendu](docs/M3.md))
**M4 — Vidéo asynchrone (lecture GIF/vidéo) : livré.** ([compte-rendu](docs/M4.md))
**M5 — Voix temps réel (SFU, appels de groupe < 150 ms) : livré.** ([compte-rendu](docs/M5.md))
**M6 — Caméra & partage d'écran : livré.** ([compte-rendu](docs/M6.md))
**M7 — Finition & distribution : en cours** (permissions par salon, config/thèmes/keybindings, profil de distribution livrés ; TUI interactive et auto-update signé restants). ([compte-rendu](docs/M7.md))

Le workspace (10 crates), la CI Windows+Linux et le cœur terminal sont en place :
raw mode (termios / console Windows), parseur d'entrée VT, renderer double-buffer + damage
(Synchronized Output, zéro alloc par frame), détection de capacités. Côté image : encodeurs
**kitty / sixel / iTerm2** (sélection automatique selon le palier) en plus des demi-blocs.
M2 ajoute la première chaîne bout en bout : protocole filaire (`ova-proto`), authentification
(`ova-auth` : Argon2id, TOTP 2FA, jetons hachés), transport **QUIC épinglé** (`ova-net`),
serveur autoritaire (`ova-server` : SQLite, présence en mémoire) et moteur de session client
(`ova-client::net`). DoD atteinte : deux comptes se parlent en DM via le serveur, 2FA et
reconnexion prouvés par des tests QUIC de bout en bout.
M3 ajoute les serveurs/guildes (salons texte/voix), un **moteur de permissions autoritaire**
(rôles, `@everyone`, contournement admin, anti-escalade), les **DM de groupe**, et l'envoi de
fichiers/images par **magasin adressé par contenu** (`ova-store`) : dédup une-seule-copie,
**sans oracle d'existence** (preuve de possession), refcount + GC. DoD atteinte : créer un
serveur, gérer des rôles, partager une image, **renvoi identique = 0 téléversement**, prouvés
de bout en bout sur QUIC.
M4 ajoute la **pipeline de lecture** média (`ova-media`) : décodage GIF pur-Rust (LZW loué),
**file de décodage anticipé bornée** + sélection **drop-late** (fluidité), horloge de lecture
(play/pause/seek/vitesse) et **synchro A/V** pilotée par une horloge audio à l'échantillon près.
On loue le codec, on écrit la cadence ; le backend vidéo FFmpeg est un joint sous feature
(désactivé, faute de libs natives ici). DoD atteinte : lecture fluide bornée, son synchro.
M5 ajoute la **voix temps réel** : plan média sur **datagrammes QUIC** (non fiables, jamais
retransmis), cadrage de paquets maison (`MediaPacket`) + **jitter buffer** borné (réordre,
dissimulation de perte, ~40 ms de latence en régime permanent), et un **SFU** serveur qui
**relaie sans transcoder** (`VoiceRooms`/`MediaHub`) avec `SPEAK`/`CONNECT` autoritaires et
mute. Le codec voix est un joint (`PassthroughCodec` pur-Rust livré ; Opus sous feature). DoD
atteinte : appel de groupe à 3 sur QUIC réel, voix relayée à tous sauf soi, rejouée dans
l'ordre et intacte, latence ≤ 150 ms — prouvé de bout en bout.
M6 ajoute la **vidéo** (caméra & écran) sur le même plan média : joint `VideoCodec`
(`RawVideoCodec` pur-Rust livré ; openh264/libvpx sous feature), **fragmentation/réassemblage**
d'une frame sur plusieurs datagrammes (une frame perdue est **jetée**, pas affichée corrompue ;
la keyframe suivante récupère), et un **SFU au courant du flux** qui lit la balise de paquet
(pas le payload) pour que le **partage d'écran soit indépendant du micro**. Caméra/écran seront
de simples backends `FrameSource` sous feature (`nokhwa`/`scap`). DoD atteinte : écran partagé
reçu intact par tous les pairs, composité en RGB terminal, dégradation propre — prouvé via le
vrai SFU.
M7 (finition) ajoute les **permissions par salon** (overrides allow/deny empilés sur les rôles,
ordre @everyone→rôles→membre, anti-escalade ; corrige aussi le gating `VIDEO`), la
**configuration client** TOML (serveur, thèmes `dark`/`light`/`high-contrast`, keybindings —
validée au chargement), et fixe le **profil de distribution** (binaire unique par OS).
Restent la **TUI interactive** complète et l'**auto-update** (différé à dessein : exige des
artefacts signés — la sécurité n'est jamais bâclée). Voir [docs/CONFIG.md](docs/CONFIG.md).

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
  ova-ui      layout & widgets : thèmes (dark/light/high-contrast), bandeau, ligne d'état, place_image
  ova-proto   protocole filaire : cadrage binaire + catalogue de messages (DM, serveurs, rôles, pièces jointes, vocal, vidéo, overrides)
  ova-auth    auth : Argon2id, TOTP 2FA, secret chiffré au repos, jetons hachés
  ova-net     transport QUIC (quinn + rustls, ring), certificat épinglé, flux de contrôle + datagrammes média
  ova-server  serveur autoritaire : SQLite, présence/routage en mémoire, permissions (serveur + par salon), poignée CAS, SFU audio/vidéo ; binaire « ova-server »
  ova-store   magasin adressé par contenu (BLAKE3) : écriture vérifiée, preuve de possession, GC
  ova-media   plan média : lecture (GIF loué, file bornée + drop-late, synchro A/V) + voix (paquet, jitter) + vidéo (joint codec, fragmentation)
  ova-client  client : session réseau QUIC + config TOML (serveur/thème/keybindings) ; binaire « ova »
```
