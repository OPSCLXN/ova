# Ova — Plan d'architecture & feuille de route (A → Z)

> Plateforme de communication **native terminal**, cross-platform **Windows + Linux** :
> comptes (2FA sans téléphone), messages privés, DM de groupe, **serveurs** (guildes) avec salons
> texte/vocaux, rôles & permissions, **appels vocaux 1-1 et de groupe**, **partage caméra**,
> **partage d'écran**, envoi de fichiers/images/vidéos avec **déduplication par contenu**.
> Client TUI + serveur maison **optimisé**. Langage : **Rust**.
>
> *C'est le plan de départ, gardé tel quel. Ce qui a été fait autrement, et pourquoi, est
> résumé dans [V1.md](V1.md).*

---

## 0. Philosophie du projet

Objectif : **perfs maximales + base réellement propre**, quitte à écrire plus de code nous-mêmes.
Limite d'ingénierie stricte :

> **On écrit nous-mêmes nos différenciateurs et nos chemins chauds. On loue la correction banalisée (codecs, crypto, runtime async, APIs OS).**

Réécrire un codec, de la crypto ou un runtime async serait **moins performant, moins sûr et moins clean**. Le vrai artisanat, c'est de savoir **quoi** écrire soi-même.

### Politique « Écrire soi-même vs Utiliser une lib éprouvée »

| On écrit nous-mêmes | On utilise une lib | Pourquoi |
|---|---|---|
| Couche terminal : raw mode (shim OS), parsing input VT, double-buffer + damage, synchronized output | (`crossterm` toléré **uniquement** en secours pour le mode VT console Windows) | Contrôle total + perfs ; crates graphiques existantes bancales |
| Encodeurs graphiques : kitty, sixel, iTerm2, demi-blocs + détection de capacités | — | **Notre valeur ajoutée** ; `ratatui-image` buggé selon terminal |
| Moteur de layout + widgets (`ova-ui`) | — | Cohérence, zéro bloat |
| Protocole fil : framing binaire versionné | `postcard` (corps des messages) | Framing = chaud → maison ; (dé)sérialisation = lib propre |
| Transport : multiplexage logique, backpressure, reconnection, **relais média (SFU)** | **`quinn` (QUIC) + `rustls`** | QUIC = TLS 1.3 + multiplexage + **datagrammes non-fiables** + congestion, déjà bien faits |
| Logique métier : comptes, serveurs, rôles/permissions, **dédup CAS** | — | C'est le produit, à nous |
| — | **Crypto primitives** : `argon2` (mdp), `totp-rs` (2FA), `rustls`/`ring`, `blake3` (hash contenu) | On ne réinvente **jamais** la crypto |
| — | **Codecs** : Opus (`audiopus`), vidéo (`ffmpeg-next` / `openh264` / `vpx` / `dav1d`) | Réécrire un codec = pire & interminable |
| — | **Capture OS** : écran (`scap`), caméra (`nokhwa`), audio (`cpal`) | APIs système |
| — | **Runtime async** : `tokio` | Réécrire un runtime = absurde |
| — | **Décodage image** : `zune-image` | Rapide et correct |
| — | **DB serveur** : SQLite (`sqlx`/`rusqlite`) → Postgres plus tard ; **email** : `lettre` (SMTP) | On ne réinvente pas une base ni un client SMTP |

**Garde-fous** : `cargo-deny` (CVE/licences/doublons), `#![forbid(unsafe_code)]` par défaut (`unsafe` cloisonné dans `ova-term`/`ova-media`), budget de crates revu à chaque milestone.

---

## 1. Spécification produit (fonctionnel)

> Hypothèses d'interprétation : **« groupes »** = DM de groupe multi-personnes (sans rôles) ;
> **« serveurs »** = guildes avec salons + rôles ; **2FA** = TOTP (pas de téléphone).

### 1.1 Comptes & authentification
- Identité : **email** + **mot de passe** + **pseudo unique** (handle, ex. `sano`, unique globalement) + **pseudo d'affichage** (libre, modifiable, non unique).
- Mots de passe : **Argon2id** (jamais en clair, jamais de hash rapide), politique de robustesse minimale.
- **2FA TOTP** (RFC 6238, appli type Authenticator), **sans numéro de téléphone** ; secret chiffré au repos ; **codes de secours** à usage unique.
- Vérification d'email à l'inscription + **reset mot de passe** par email (`lettre`/SMTP).
- Sessions : **tokens opaques révocables** côté serveur (liste des appareils, déconnexion à distance) + refresh ; pas de JWT auto-portant pour garder la révocation simple.
- Anti-abus : rate-limiting login/2FA, verrouillage progressif.

### 1.2 Relations & messagerie privée
- Découverte/ajout **par pseudo unique**.
- **MP (DM) 1-1** et **DM de groupe** (plusieurs personnes, légers, sans rôles).
- Fonctions message : texte, pièces jointes, édition/suppression, accusés/lecture (léger), typing indicator.

### 1.3 Serveurs (guildes)
- Un **serveur** contient des **salons** : **texte** et **vocaux**.
- Propriétaire (owner), **invitations** (liens/codes), membres, bannissements.
- Catégories de salons (optionnel), ordre, sujets.

### 1.4 Rôles & permissions (léger mais réel)
- **Rôles** par serveur, **hiérarchie** par position, couleur/nom.
- Permissions en **bitflags** : `VIEW_CHANNEL, SEND_MESSAGES, ATTACH_FILES, MANAGE_MESSAGES, MANAGE_CHANNELS, MANAGE_ROLES, KICK_MEMBERS, BAN_MEMBERS, MANAGE_SERVER, CONNECT (voix), SPEAK, VIDEO (cam/écran), ADMINISTRATOR (bypass)`.
- Owner = tous droits. **Overrides par salon** (allow/deny) = optionnel (v2) pour rester léger.
- **Résolution** : permissions **autoritaires côté serveur**, calcul = base rôles + overrides, jamais fait côté client.

### 1.5 Voix, vidéo & partages
- **Appel vocal 1-1** et **de groupe** (plusieurs personnes).
- **Salons vocaux** de serveur (rejoindre/quitter) + **appels ad-hoc** en DM/groupe.
- **Partage caméra** (`nokhwa`) et **partage d'écran** (`scap`) comme sources vidéo.
- Tout le média transite par le **SFU serveur** (forward sans retranscodage), contrôle du mute/cam/stream.

### 1.6 Pièces jointes & déduplication (voir §3)
- Envoi de **fichiers, images, vidéos**.
- **Si on renvoie exactement le même contenu, pas de ré-upload** : réutilisation du blob existant via stockage adressé par contenu.

---

## 2. Modèle de données (entités)

`User(id, handle unique, display_name, email, created_at)` ·
`Credential(user_id, argon2_hash)` · `TotpSecret(user_id, enc_secret, enabled)` · `RecoveryCode(user_id, hash, used)` ·
`Session(id, user_id, token_hash, device, created, last_seen, revoked)` ·
`Server(id, owner_id, name, icon_blob)` · `Channel(id, server_id?, kind{text,voice}, name, topic, position)` ·
`Member(server_id, user_id, nickname, joined_at)` · `Role(id, server_id, name, color, position, perms_bitflags)` ·
`RoleAssignment(member, role)` · `PermissionOverride(channel_id, target{role|member}, allow, deny)` *(v2)* ·
`Dm(id, is_group, name?)` · `DmParticipant(dm_id, user_id)` ·
`Message(id, channel_or_dm, author_id, body, created, edited, reply_to?)` ·
`Attachment(message_id, blob_hash, filename, mime, size)` ·
`Blob(hash BLAKE3, size, mime, refcount, created)` ·
`CallSession(id, scope{channel|dm}, participants, media_state)`.

Relations descendantes, index sur les clés de requête chaudes (messages par salon + temps, membres par serveur).

---

## 3. Déduplication — stockage adressé par contenu (CAS)

**Principe** : la clé d'un blob = **BLAKE3-256** de son contenu (rapide, sûr). Un contenu identique ⇒ une seule copie physique ; les messages **référencent** le hash.

**Handshake d'upload (évite le ré-upload)**
1. Le client **hash localement** le fichier → `AttachOffer{hash, size, mime}`.
2. Serveur :
   - blob **connu** ⇒ `AlreadyHave` → le client **référence** juste le hash dans son message (0 octet uploadé) ;
   - blob **inconnu** ⇒ `NeedUpload{upload_id}` → le client **streame** les octets (flux QUIC dédié) → serveur **vérifie le hash à la réception** (rejet si mismatch) puis stocke.
3. **Comptage de références** : +1 par pièce jointe, −1 à la suppression ; **GC** des blobs à refcount 0 (après délai de grâce).

**Disposition disque** : `blobs/<aa>/<bb>/<hash>` + ligne `Blob` (hash, taille, mime, refcount).

**Le piège (tu m'as laissé réfléchir) — oracle d'existence**
La dédup globale cross-utilisateur permet à un attaquant de **tester si un fichier existe** en offrant son hash (réponse `AlreadyHave` = « quelqu'un l'a déjà »). Mitigations retenues :
- **v1 recommandée** : une seule copie physique (dédup globale au stockage) **mais** le « skip upload » est **gated par une preuve de possession** — le serveur envoie un **défi** (ex. renvoyer N octets à un offset aléatoire, ou un MAC sur une plage) ; sans preuve, on **exige l'upload**. → on gagne le disque **sans** l'oracle.
- **Alternative simple v1** : dédup **scindée par conversation/serveur** (pas de fuite cross-contexte, gain disque moindre).

**Évolutions** : **chunking défini par contenu** (FastCDC) pour dédup partielle des gros fichiers ; cache client des hashes connus pour sauter le handshake.

---

## 4. Structure du workspace (Cargo workspace)

```
ova/
├─ Cargo.toml  rust-toolchain.toml  deny.toml
├─ docs/  benches/  xtask/
└─ crates/
   ├─ ova-core/    # types partagés, config, erreurs, logging (tracing), ids, temps
   ├─ ova-term/    # TERMINAL: raw mode, input, capabilities, encodeurs graphiques, renderer
   ├─ ova-ui/      # layout + widgets (sur ova-term) : login/2FA, serveurs, salons, appels
   ├─ ova-media/   # decode/scale/encode images+vidéo, audio, caméra, capture écran
   ├─ ova-proto/   # protocole fil: messages + framing (partagé)
   ├─ ova-net/     # transport async QUIC, plomberie client + serveur
   ├─ ova-auth/    # Argon2id, TOTP, codes de secours, sessions, tokens email
   ├─ ova-store/   # stockage adressé par contenu (CAS) + refcount GC
   ├─ ova-server/  # binaire serveur (chat, présence, rôles, SFU, DB, blobs)
   └─ ova-client/  # binaire client TUI
```
Couches : `client → ui → term → core` · `client/server → net → proto → core` · `server → {auth, store, media?, core}`. Aucune remontée.

---

## 5. `ova-term` — le cœur (écrit nous-mêmes)

- **Raw mode** : `termios` (Unix) / `SetConsoleMode` + `ENABLE_VIRTUAL_TERMINAL_PROCESSING`/`_INPUT` + UTF-8 (Windows) ; restauration RAII sur panic/exit.
- **Parsing input** : machine à états VT incrémentale (touches+modificateurs, souris SGR 1006, bracketed paste 2004, focus 1004, resize) — zéro alloc par événement.
- **Renderer** : grille double-buffer + **damage**, truecolor, **Synchronized Output (DEC 2026)**, boucle **zéro allocation**.
- **Capabilities** : requêtes avec timeout (DA1/DA2, requête kitty, sixel via DA, XTGETTCAP) + fallback env (`TERM`, `TERM_PROGRAM`, `KITTY_WINDOW_ID`, `WT_SESSION`, `WEZTERM_PANE`) →
```rust
struct Capabilities { image: ImageTier, video: bool, truecolor: bool, mouse: bool, sync_output: bool }
enum ImageTier { None, HalfBlock, Sixel, Iterm2, Kitty }
```
- **Encodeurs** : Kitty (base64 direct `t=d`, placement/suppression/animation), Sixel (quantif palette maison), iTerm2 (OSC 1337), demi-blocs (`▀` fg/bg truecolor, fallback universel). `trait ImageSink`.

---

## 6. `ova-ui` — layout & widgets

- Layout par contraintes (flex), widgets : liste serveurs/salons, membres+rôles, fil de messages (virtualisé), saisie multi-ligne, surface image/vidéo, fenêtre d'appel (grille des flux), modales (login, 2FA, invitations).
- **Compat non bloquante (consigne)** : bandeau discret au lancement si `image == None` ; **ligne d'état permanente** dans un coin, ex. `🖼 kitty ✓ · 🎞 vidéo ✓` / `🖼 ✗ (blocs) · 🎞 ✗`.

---

## 7. `ova-proto` — protocole fil

- **Framing** : `[u32 len][u16 ver][u16 type][payload postcard]`, borné (anti-DoS).
- Plans séparés : **control** (fiable, flux QUIC) / **media** (datagrammes QUIC).
- **Catalogue** : `Hello/Auth{email,pwd}`, `TotpChallenge/Verify`, `Session`, `Presence`, `UserSearch(handle)`,
  `ServerList/Create/Join`, `ChannelList/Create`, `RoleList/Assign`, `Message{body,attachments}`, `Typing`, `Edit/Delete`,
  `AttachOffer{hash,size,mime}` → `AlreadyHave | NeedUpload | PossessionChallenge`, `DmOpen{group?}`,
  `CallJoin/Leave{scope}`, `MediaState{mic,cam,screen}`, `Ack`, `Error`.

---

## 8. `ova-net` + serveur (optimisé Rust)

- **Transport QUIC (`quinn`+`rustls`)** : 1 connexion/client ; **flux fiables** multiplexés (control, pas de head-of-line entre salons) ; **datagrammes** pour audio/vidéo ; 0-RTT reconnect.
- **Client** : 1 réacteur `tokio`, connexion/reconnection, backpressure bornée.
- **Serveur** :
  - État chaud **en mémoire** (présence, sessions, routage média) ; persistance via `ova-store` (blobs) + DB (SQLite→Postgres) pour comptes/serveurs/messages.
  - **Autorité des permissions** côté serveur (chaque action vérifiée).
  - **SFU média** : forward sélectif des flux (voix/cam/écran) sans retranscoder ; gestion mute/stream ; appels de groupe.
  - **Optimisations** : zero-copy (`bytes`), requêtes préparées + pool, cache LRU des données chaudes, écritures groupées, backpressure, tâches par connexion légères (tokio), métriques (`tracing`).

---

## 9. `ova-media` — pipeline (libs éprouvées)

- **Images** : `zune-image` → scaling vers grille (cache LRU) → `ImageSink`.
- **Vidéo (fichiers)** : `ffmpeg-next` démux+decode → file de frames → scaling → encodeur → **blit cadencé** ; audio → ring buffer → `cpal`.
- **Voix** : `cpal` capture → **Opus** → datagrammes ; réception → Opus → playback ; jitter buffer ; (AEC/denoise plus tard).
- **Caméra** : `nokhwa` → encode (VP8/H.264) → media-plane.
- **Écran** : `scap` (Windows.Graphics.Capture / PipeWire / X11) → encode → media-plane.

---

## 10. Performance — budgets (gates CI)

- Entrée → repaint **< 8 ms** p99 ; boucle de rendu **0 alloc/frame**.
- Vidéo/écran terminal **15–30 fps** bornés par la grille de cellules.
- Voix bout-en-bout **< 150 ms**.
- Serveur : objectif **N milliers** de connexions QUIC/instance, latence de routage média basse (forward, pas de transcodage).
- Mesure : `criterion` + `cargo flamegraph`, gates de non-régression.

---

## 11. Sécurité

- **Argon2id** (mdp), **TOTP** + codes de secours, vérif email, reset par email.
- TLS 1.3 partout (QUIC/`rustls`) ; tokens opaques révocables ; rate-limiting ; verrouillage login.
- **Permissions autoritaires serveur** (jamais confiance au client).
- **CAS** : vérif hash serveur + **preuve de possession** anti-oracle (§3).
- Validation stricte du proto (tailles bornées) ; **fuzzing** (parseur input, décodeur proto) ; `unsafe` audité ; `cargo-deny`.

---

## 12. Cross-platform

- `cfg(target_os)` isolé dans un module `platform` par crate concernée ; CI matrice **Linux + Windows** (build/clippy/tests/benches).
- Binaire unique/OS (`x86_64-unknown-linux-musl`, `x86_64-pc-windows-msvc`).

---

## 13. Feuille de route (milestones + Definition of Done)

- **M0 — Fondation terminal.** Workspace + CI + `ova-core` + `ova-term` (raw mode Win/Linux, input, double-buffer+damage, détection capacités, demi-blocs) + `ova-ui` minimal (bandeau + ligne d'état). *DoD :* démo image demi-blocs Win & Linux, palier affiché, sortie propre.
- **M1 — Images HD.** Encodeurs kitty + sixel + iTerm2 ; sélection auto ; visionneuse. *DoD :* image nette selon palier ; golden tests des séquences.
- **M2 — Comptes & chat privé.** `ova-auth` (email+mdp Argon2id, **TOTP**, sessions, vérif email) + `ova-proto`/`ova-net` (QUIC) + `ova-server` + client : inscription/login/2FA, recherche par handle, **MP 1-1**, présence, historique. *DoD :* deux comptes se parlent en DM via le serveur, 2FA fonctionnel, reconnection OK.
- **M3 — Serveurs, groupes, rôles & fichiers.** Serveurs + salons texte, **DM de groupe**, **rôles/permissions** (autorité serveur), **envoi fichiers/images** + **CAS dédup** (handshake + preuve de possession). *DoD :* créer un serveur, gérer rôles, partager une image (HD si terminal capable), ré-envoi identique = 0 upload.
- **M4 — Vidéo asynchrone.** Lecture vidéos/GIF partagés (FFmpeg) + audio synchro + contrôles. *DoD :* lecture fluide bornée, son synchro.
- **M5 — Voix temps réel (1-1 & groupe).** Opus + media-plane QUIC + **SFU** + salons vocaux + jitter buffer. *DoD :* appel de groupe stable < 150 ms.
- **M6 — Caméra & partage d'écran.** `nokhwa` + `scap` → encode → SFU → décode + blit ; contrôles mute/cam/stream. *DoD :* cam + écran visibles chez les pairs (terminaux capables), dégradation propre.
- **M7 — Polish & distribution.** Permission overrides par salon (optionnel), thèmes, keybindings, config, packaging (binaire unique/OS), auto-update, docs utilisateur.

Chaque milestone : tests verts, `clippy -D warnings`, benches sans régression, doc à jour.

---

## 14. Tests & qualité

- Unitaires : proto (round-trip + golden), encodeurs graphiques (golden), **permissions** (matrice rôles), **CAS** (dédup + preuve de possession + GC), auth (Argon2/TOTP).
- Intégration : client↔serveur (QUIC loopback), multi-clients, scénarios serveurs/rôles.
- Simulation de capacités terminal (chaque palier). Fuzzing input/proto. Benches criterion + gates.
- Outillage : `rustfmt`, `clippy -D warnings`, `cargo-deny`, CI Win+Linux, couverture.

---

## 15. Compatibilité terminaux (ce que voit l'utilisateur)

| Terminal | Palier image | Vidéo | Note |
|---|---|---|---|
| kitty | Kitty | ✓ | qualité max |
| WezTerm (Win+Linux) | Kitty/iTerm2 | ✓ | **recommandé cross-platform** |
| Ghostty | Kitty | ✓ | Linux/macOS |
| Konsole | Sixel | ✓ | récent |
| Windows Terminal (Win11 ≥1.22) | Sixel | ✓ | **défaut Win11**, sans rien installer |
| foot / xterm (+sixel) | Sixel | ✓ | selon build |
| GNOME Terminal / console Win10 | Demi-blocs | ✗ (dégradé) | pas d'image fiable |

Comportement : **jamais bloquant** — bandeau + ligne d'état ; HD auto si dispo, demi-blocs sinon ; on **recommande** WezTerm/kitty sans imposer.

---

## 16. Prérequis de dev

- Rust (`rustup`) ; cibles `x86_64-pc-windows-msvc`, `x86_64-unknown-linux-musl`.
- Libs natives (dev) : FFmpeg, libopus, PipeWire (Linux), de quoi `nokhwa` (caméra) ; serveur SMTP (ou maildev en dev) pour les emails.
- Test visuel des images sur terminaux **locaux** (WezTerm, Windows Terminal, kitty) — pas via SSH (`TERM=linux` ne rend rien).
