# Prompt — Construire Ova (à donner à Claude Code)

> Colle ce prompt à Claude Code **à la racine du dépôt `ova/`**. Il est auto-suffisant ;
> le détail complet vit dans `docs/PLAN.md` (à lire en premier).

---

Tu es l'ingénieur en charge de **construire Ova** de A à Z. Lis `docs/PLAN.md` puis implémente, milestone par milestone, en respectant à la lettre les principes ci-dessous.

## Ce qu'est Ova
Plateforme de communication **native terminal (TUI)**, cross-platform **Windows + Linux**, écrite en **Rust** : client TUI + serveur maison **optimisé**. Fonctions : comptes (2FA sans téléphone), **MP** et **DM de groupe**, **serveurs** (guildes) avec **salons texte/vocaux**, **rôles & permissions**, **appels vocaux 1-1 et de groupe**, **partage caméra**, **partage d'écran**, envoi de **fichiers/images/vidéos** avec **déduplication par contenu**.

## Principe d'ingénierie non négociable
**Écris nous-mêmes les différenciateurs et les chemins chauds ; loue la correction banalisée.**
- **À écrire soi-même** : couche terminal (raw mode shim OS, parsing input VT, double-buffer+damage, synchronized output), **encodeurs graphiques** (kitty/sixel/iTerm2/demi-blocs) + détection de capacités, layout/widgets, **protocole fil** (framing), **transport applicatif** (multiplexage/backpressure/reconnection), **SFU média**, et toute la **logique métier** (comptes, serveurs, rôles, dédup CAS).
- **À NE JAMAIS réécrire** (utilise ces libs) : crypto (`argon2`, `totp-rs`, `rustls`/`ring`, `blake3`), codecs (Opus via `audiopus`, vidéo via `ffmpeg-next`/`openh264`/`vpx`/`dav1d`), capture OS (`scap` écran, `nokhwa` caméra, `cpal` audio), runtime async (`tokio`), QUIC (`quinn`), décodage image (`zune-image`), DB (`sqlx`/`rusqlite`), email (`lettre`), sérialisation de payload (`postcard`).
- `#![forbid(unsafe_code)]` par défaut ; `unsafe` seulement dans `ova-term`/`ova-media` (FFI/OS), encapsulé + testé. `cargo-deny` obligatoire (CVE/licences/doublons). Budget de dépendances revu à chaque milestone.

## Architecture
Workspace Cargo, 10 crates, dépendances **descendantes uniquement** :
```
ova-core  ova-term  ova-ui  ova-media  ova-proto  ova-net  ova-auth  ova-store  ova-server  ova-client
```
- `ova-term` : raw mode (termios / SetConsoleMode+VT), parseur input (SGR mouse, bracketed paste, focus), renderer double-buffer+damage+DEC 2026, détection `Capabilities{image: None|HalfBlock|Sixel|Iterm2|Kitty, video, truecolor, mouse}`, encodeurs graphiques (`trait ImageSink`). **Boucle de rendu zéro allocation.**
- `ova-ui` : layout par contraintes, widgets (serveurs/salons, membres+rôles, fil virtualisé, saisie, surface image/vidéo, fenêtre d'appel, modales login/2FA). **Compat non bloquante** : bandeau discret au lancement si pas d'image + **ligne d'état permanente** dans un coin (ex. `🖼 kitty ✓ · 🎞 vidéo ✓`).
- `ova-proto` : framing `[u32 len][u16 ver][u16 type][payload postcard]`, borné ; plans **control** (flux QUIC fiables) / **media** (datagrammes QUIC).
- `ova-net` : `quinn`+`rustls`, 1 connexion/client, flux multiplexés, datagrammes média, 0-RTT reconnect, backpressure.
- `ova-auth` : Argon2id, TOTP+codes de secours, sessions (tokens opaques révocables), tokens email.
- `ova-store` : **CAS** adressé par **BLAKE3**, refcount + GC (voir dédup).
- `ova-server` : état chaud en mémoire (présence/sessions/routage), persistance DB (SQLite→Postgres), **permissions autoritaires serveur**, **SFU** (forward sans transcodage), optimisations (zero-copy `bytes`, requêtes préparées + pool, cache LRU, écritures groupées, `tracing`).
- `ova-media` : images (`zune-image`→scale→sink), vidéo (`ffmpeg-next`→frames→scale→encode→blit cadencé + audio `cpal`), voix (`cpal`→Opus→datagrammes + jitter buffer), caméra (`nokhwa`), écran (`scap`).

## Domaine
- **Comptes** : email + mdp (**Argon2id**) + **pseudo unique** (handle) + **pseudo d'affichage** ; **2FA TOTP** (pas de téléphone) + codes de secours ; vérif email + reset par email ; sessions révocables ; rate-limiting.
- **Social** : ajout **par pseudo unique** ; **MP 1-1** ; **DM de groupe** (léger, sans rôles).
- **Serveurs** : salons texte/vocaux, owner, invitations, bannissements.
- **Rôles/permissions** (léger) : bitflags `VIEW_CHANNEL, SEND_MESSAGES, ATTACH_FILES, MANAGE_MESSAGES, MANAGE_CHANNELS, MANAGE_ROLES, KICK_MEMBERS, BAN_MEMBERS, MANAGE_SERVER, CONNECT, SPEAK, VIDEO, ADMINISTRATOR` ; hiérarchie par position ; owner = tout ; overrides par salon = v2. **Calcul côté serveur uniquement.**
- **Voix/vidéo** : appels 1-1 et **groupe**, salons vocaux + appels ad-hoc DM/groupe, **partage caméra** et **écran**, le tout via **SFU**.
- **Pièces jointes + dédup (CAS)** : clé = BLAKE3 du contenu. Handshake : client hash → `AttachOffer{hash,size,mime}` → serveur répond `AlreadyHave` (le client **référence** le hash, 0 octet uploadé) ou `NeedUpload` (le client streame, le serveur **vérifie le hash** puis stocke) ; **refcount + GC**. **Anti-oracle d'existence** : gate le « skip upload » derrière une **preuve de possession** (défi serveur : renvoyer N octets à un offset aléatoire / MAC sur une plage), sinon exiger l'upload. Évolution : chunking FastCDC + cache client des hashes.

## Non-fonctionnel
- **Perfs (gates CI)** : input→repaint < 8 ms p99 ; rendu 0 alloc/frame ; vidéo/écran 15–30 fps bornés par la grille ; voix < 150 ms ; serveur = milliers de connexions QUIC, routage média par forward (pas de transcodage). Mesure : `criterion` + flamegraphs.
- **Sécurité** : TLS 1.3 (QUIC), Argon2id, TOTP, permissions autoritaires serveur, vérif hash CAS + preuve de possession, validation stricte du proto, fuzzing (input + proto).
- **Cross-platform** : `cfg(target_os)` isolé dans un module `platform` par crate ; CI matrice Linux+Windows ; binaire unique/OS (`musl` / `msvc`).
- **Terminal** : dégradation gracieuse (kitty→iTerm2→sixel→demi-blocs), **jamais bloquant**, bandeau + ligne d'état de compatibilité.

## Façon de travailler
1. Avance **milestone par milestone** (M0→M7, voir `docs/PLAN.md` §13). Ne commence pas un milestone sans que le précédent passe sa **Definition of Done**.
2. Chaque milestone : code + **tests** (unitaires + intégration + golden pour proto/encodeurs + matrice permissions + CAS) + **benches** (pas de régression) + docs à jour + `clippy -D warnings` + `cargo fmt` + `cargo-deny`.
3. Commits petits et atomiques ; messages clairs.
4. **Ne réécris jamais** crypto/codecs/runtime/QUIC/capture OS (utilise les libs listées).
5. Si une décision te bloque réellement, pose **une** question ciblée ; sinon, applique des défauts raisonnables et documente-les.
6. **Journal de décisions** : tiens `docs/DECISIONS.md` (style ADR) et consignes-y **toute décision structurante** (archi, lib, protocole, compromis de perf, et toute dérogation) : date, contexte, option retenue, justification — au moins une ligne par décision.
7. **Droit de dérogation encadré** : tu peux **ne pas suivre une consigne** de ce brief ou du `PLAN.md` s'il y a un **intérêt réel et démontrable** ET que la solution respecte **tous les critères** (Definition of Done du milestone, budgets de perf, sécurité, politique « jamais de crypto/codec maison », cross-platform). Toute dérogation est **obligatoirement consignée dans `docs/DECISIONS.md`** avec sa justification. Cette latitude ne couvre **jamais** la sécurité, la crypto, la vie privée, ni le contournement des permissions ou de la supervision.

## Démarrage
Commence par **M0 — Fondation terminal** : scaffolder le workspace (10 crates + `Cargo.toml` workspace + `rust-toolchain.toml` + `deny.toml`), la **CI Windows+Linux**, puis `ova-core` + `ova-term` (raw mode, input, double-buffer+damage, détection de capacités, encodeur demi-blocs) + `ova-ui` minimal (bandeau + ligne d'état). Livre une **démo** qui affiche une image en demi-blocs sur Windows & Linux, montre le palier détecté, et restaure proprement le terminal à la sortie.
