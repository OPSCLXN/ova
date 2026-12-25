# Journal de décisions (ADR)

> Décisions structurantes d'Ova : archi, libs, protocole, compromis de perf, et
> **toute dérogation** au brief / `PLAN.md`. Format léger (ADR). Une entrée par
> décision, datée. Les dérogations sont marquées **DÉROGATION** et justifiées
> (cf. règle « droit de dérogation encadré » du brief).

---

## ADR-0001 — Toolchain Rust épinglée, edition 2021
- **Date :** 2026-12-20 · **Milestone :** M0
- **Contexte :** besoin de builds reproductibles (dev + CI Windows/Linux).
- **Décision :** `rust-toolchain.toml` épingle `1.100.1` (profil minimal + `rustfmt`/`clippy`). Edition **2021** pour tout le workspace.
- **Justification :** reproductibilité ; edition 2021 est la plus éprouvée. Les cibles croisées (`musl`/`msvc`) sont ajoutées explicitement en CI, pas dans le fichier, pour qu'un `cargo build` local ne télécharge pas de std croisée. Bump délibéré (noté ici) plutôt que dérive.

## ADR-0002 — Workspace 10 crates, couches descendantes, stubs en M0
- **Date :** 2026-12-20 · **Milestone :** M0
- **Contexte :** le brief fixe 10 crates aux dépendances strictement descendantes.
- **Décision :** workspace Cargo avec `ova-core ova-term ova-ui ova-media ova-proto ova-net ova-auth ova-store ova-server ova-client`. En M0, seuls `ova-core`, `ova-term`, `ova-ui`, `ova-client` ont du contenu ; les 6 autres sont des **stubs** compilables (doc du rôle + `#![forbid(unsafe_code)]`).
- **Justification :** la structure complète existe dès M0 (DoD « scaffolder le workspace ») sans code mort. Les arêtes de dépendances sont ajoutées au moment où une crate est réellement implémentée ; idem pour les entrées internes de `[workspace.dependencies]` (évite les warnings `unused_workspace_dependencies`).

## ADR-0003 — `unsafe` confiné à `ova-term` (module `platform`)
- **Date :** 2026-12-20 · **Milestone :** M0
- **Contexte :** raw mode = FFI OS (termios / API console Windows).
- **Décision :** `#![forbid(unsafe_code)]` partout, **sauf** `ova-term` (et plus tard `ova-media`). Dans `ova-term`, tout `unsafe` vit dans `platform::{unix,windows,fallback}`, encapsulé derrière des fns sûres, chaque bloc commenté `// SAFETY:`. Lint workspace `unsafe_op_in_unsafe_fn = deny`.
- **Justification :** politique du brief (« écrire le cœur, louer la correction banalisée »). Surface `unsafe` minimale et testable ; un backend `fallback` sans `unsafe` permet de compiler hors Unix/Windows.

## ADR-0004 — Truecolor supposé sur tout TTY non-`dumb` (heuristique) — **DÉROGATION mineure**
- **Date :** 2026-12-20 · **Milestone :** M0
- **Contexte :** le palier demi-blocs s'appuie sur des couleurs 24 bits fg/bg.
- **Décision :** `Capabilities::from_env` considère truecolor = vrai dès qu'on a un TTY dont `TERM != dumb` (renforcé par `COLORTERM`, terminaux connus…). Le renderer émet toujours du SGR 24 bits.
- **Justification :** les terminaux cibles (cf. `PLAN.md` §15) sont tous truecolor ; sur un émulateur 256 couleurs, le SGR 24 bits est **approximé** par le terminal (dégradation visuelle acceptable). **Dérogation** à une détection stricte : n'affecte ni la sécurité, ni la crypto, ni le cross-platform ; raffinement possible via un fallback 256 couleurs plus tard.

## ADR-0005 — Probe de capacités M0 limité (DECRQM 2026 + DA1 sixel)
- **Date :** 2026-12-20 · **Milestone :** M0
- **Contexte :** `PLAN.md` §5 liste DA1/DA2, requête kitty, sixel, XTGETTCAP avec timeout.
- **Décision :** en M0, le probe interactif envoie `CSI ? 2026 $ p` (DECRQM) puis `CSI c` (DA1, sentinelle) et parse les réponses (`parse_probe`, pur + testé) → raffine **sixel** et **sync_output**. kitty/iTerm2 restent détectés par l'environnement. La requête graphique kitty et XTGETTCAP sont **reportées en M1**.
- **Justification :** éviter d'émettre une requête graphique qui s'imprimerait en clair sur un terminal non-kitty avant l'écran alternatif ; M1 (encodeurs) la fera derrière l'alt-screen. Le parsing est entièrement testé ; l'I/O est strictement bornée (250 ms, jamais bloquante).

## ADR-0006 — Crates `publish = false`, licence du projet laissée au propriétaire
- **Date :** 2026-12-20 · **Milestone :** M0
- **Contexte :** Cargo/cargo-deny veulent une licence ; ce ne sont pas des libs crates.io.
- **Décision :** toutes les crates sont `publish = false` sans champ `license`. `cargo-deny` ignore les crates privées (`licenses.private.ignore = true`).
- **Justification :** ne pas imposer un choix de licence open-source au propriétaire du dépôt. La politique de licences `cargo-deny` s'applique aux **dépendances** (liste blanche permissive).

## ADR-0007 — `clippy::doc_markdown` désactivé — **DÉROGATION**
- **Date :** 2026-12-20 · **Milestone :** M0
- **Contexte :** j'avais activé quelques lints « pedantic » utiles ; `doc_markdown` s'est révélé bruyant.
- **Décision :** retirer `doc_markdown` des lints workspace ; garder `semicolon_if_nothing_returned` et `needless_pass_by_value`.
- **Justification :** la prose d'Ova regorge de noms de produits/protocoles en casse mixte (iTerm2, WezTerm, DoS, FastCDC, PipeWire…) que `doc_markdown` prend pour des identifiants à mettre en `code`. **Dérogation** à « activer les lints pedantic utiles » : purement stylistique, sans impact DoD/perf/sécurité/crypto/cross-platform.

## ADR-0008 — Renderer : damage + SGR complet au changement de style, DEC 2026 inconditionnel, auto-wrap off
- **Date :** 2026-12-20 · **Milestone :** M0
- **Contexte :** boucle de rendu « zéro alloc » et budget input→repaint < 8 ms.
- **Décision :** double-buffer + damage par runs ; le **pen** n'émet un SGR que si le style change, et dans ce cas émet un SGR **complet** (`reset` puis attributs+couleurs). Chaque frame est encadrée par Synchronized Output (DEC 2026) **émise inconditionnellement**. L'auto-wrap (DECAWM) est **désactivé** pendant le dessin ; le curseur est repositionné (CUP) à chaque run.
- **Justification :** SGR complet = correct quel que soit l'état précédent, peu d'octets en plus (optim incrémentale possible plus tard). DEC 2026 inconnue est ignorée sans danger par les terminaux qui ne la gèrent pas. Auto-wrap off supprime le bug classique de scroll quand on écrit la cellule en bas à droite. Zéro alloc : buffers `out`/`front` réutilisés, formatage entier/char sur pile.

## ADR-0009 — Demi-blocs = truecolor ; image de démo générée procéduralement (pas de codec en M0)
- **Date :** 2026-12-20 · **Milestone :** M0
- **Contexte :** `ImageSink` demi-blocs a besoin de pixels RGB ; le décodage d'images est du ressort d'`ova-media`.
- **Décision :** `HalfBlockSink` mappe 2 pixels verticaux par cellule (`▀`, fg=haut, bg=bas) ; la démo construit son image **procéduralement** (anneau arc-en-ciel sur dégradé) via `RgbImage::from_fn`.
- **Justification :** M0 reste auto-suffisant sans dépendre d'un décodeur ; le décodage réel (PNG/JPEG via `zune-image`) arrive en M1. La démo exerce le pipeline complet (scaling nearest + blit + diff).

## ADR-0010 — Budget de dépendances M0
- **Date :** 2026-12-20 · **Milestone :** M0
- **Décision :** dépendances d'exécution : `thiserror` (erreurs), `libc` (Unix, FFI), `windows-sys` (Windows, FFI). Dev : `criterion` (features réduites : ni plotters ni rayon). Pas de `tokio`/`quinn`/crypto/codecs en M0.
- **Justification :** seules des libs « correction banalisée » strictement nécessaires au cœur terminal. `criterion` allégé pour limiter le graphe dev. Revu à chaque milestone (`cargo-deny` : CVE/licences/doublons).

## ADR-0011 — Binaire `ova` : interactif sur TTY, aperçu texte sinon
- **Date :** 2026-12-20 · **Milestone :** M0
- **Contexte :** la démo doit tourner en CI / dans un pipe sans bloquer.
- **Décision :** `ova-client` fournit le binaire `ova`. S'il détecte un TTY (stdin+stdout) → mode plein écran ; sinon → rapport de capacités + **aperçu ASCII** de l'image, puis sortie `0`.
- **Justification :** DoD « restaure proprement à la sortie » + testabilité ; `read_timeout` ne bloque jamais au-delà de l'échéance, et le chemin non-TTY n'entre jamais en raw mode.

## ADR-0012 — CI : `clippy -- -D warnings` plutôt que `RUSTFLAGS` global
- **Date :** 2026-12-20 · **Milestone :** M0
- **Contexte :** `RUSTFLAGS=-D warnings` s'applique aussi aux **dépendances** et peut casser le build sur un warning tiers.
- **Décision :** le gate « warnings = erreurs » passe par `cargo clippy --workspace --all-targets --all-features -- -D warnings` (n'affecte que nos crates). `setup-rust-toolchain` est invoqué avec `rustflags: ""` pour neutraliser son défaut `-D warnings`.
- **Justification :** gate strict sur notre code sans fragilité vis-à-vis des warnings des dépendances.

## ADR-0013 — Images vers le terminal : PNG écrit main, compression louée
- **Date :** 2026-12-22, revue le 2026-12-24 · **Milestones :** M1, M12
- **Contexte :** iTerm2 veut un **fichier image** ; kitty en accepte un, ou des points bruts ; les deux le veulent en base64. La politique interdit de réécrire crypto et codecs. Les premières versions envoyaient les points sans compression : bon pour une photo de temps en temps, pas pour un film.
- **Décision :** `ova-term::codec` fournit base64 (RFC 4648) et CRC-32 ; `ova-term::png` écrit le conteneur et le filtre (chaque point moins le précédent) ; la compression est **louée** : `fdeflate`, faite pour cela et déjà dans l'arbre par `png`. kitty et iTerm2 reçoivent tous deux ce fichier.
- **Mesuré** (`fdeflate`, filtre compris) : 0,25 ms par image de 640 × 360, 1,6 ms par écran de 1920 × 1080 ; 15 à 20 fois moins d'octets pour un écran, 3 à 5 pour une photo. Une image de 1280 × 720 prend 38 ms à Konsole au lieu de 182, 19 à kitty au lieu de 25.
- **Numéros kitty réemployés :** Konsole garde l'image de chaque numéro jusqu'à ce qu'une autre le prenne, même quand on lui dit de la libérer (lu dans son code, vu : 4 Mo de plus par seconde de film). Un film n'emploie que deux numéros ; Konsole reste à 80 Mo.

## ADR-0014 — Deux modèles de rendu d'image : cellules (demi-blocs) vs hors-bande (graphiques)
- **Date :** 2026-12-22 · **Milestone :** M1
- **Contexte :** le renderer est une grille de cellules ; kitty/sixel/iTerm2 sont des séquences d'échappement positionnées au curseur, par-dessus la grille.
- **Décision :** deux traits distincts. `ImageSink` (demi-blocs) écrit **dans** la `Surface`. `graphics::GraphicsEncoder` (kitty/iTerm2/sixel) **produit des octets** que l'appelant écrit via `Terminal::write_graphics(point, bytes)` **après** `present`. `ui::place_image` encapsule le choix (pur, testable) et renvoie `ImagePlacement::{Cells, Graphics}`.
- **Justification :** ne pas polluer la boucle de rendu zéro-alloc avec des payloads d'image ; garder un seul point de décision par palier. Le compositing fin image/texte (messages du chat) viendra en M3 ; en M1 l'image occupe une zone statique.

## ADR-0015 — Probe M1 étendu derrière l'écran alternatif (lève le report ADR-0005)
- **Date :** 2026-12-22 · **Milestone :** M1
- **Contexte :** ADR-0005 reportait la requête graphique kitty et la taille de cellule à M1, une fois l'alt-screen disponible.
- **Décision :** le probe envoie désormais, **après** le passage à l'écran alternatif (`CSI ? 1049 h`), dans l'ordre : DECRQM 2026, `CSI 14 t` + `CSI 18 t` (taille zone texte px + cellules → **px par cellule**), la **requête graphique kitty** (`APC Gi=31,…,a=q;…`), puis `CSI c` (DA1, sentinelle). Parsing pur dans `parse_probe` (XTWINOPS `4;H;W` / `8;r;c`, APC `G…OK`). Nouvelle `Terminal::cell_metrics()`.
- **Justification :** toute réponse parasite tombe sur l'écran alternatif (invisible). La taille de cellule alimente la rasterisation sixel/kitty/iTerm2 ; fallback 10×20 px si non sondée. I/O bornée (250 ms), jamais bloquante.

## ADR-0016 — Couleurs du sixel : choix maison, assez rapide pour des films
- **Date :** 2026-12-22, revue le 2026-12-24 · **Milestones :** M1, M12
- **Contexte :** le sixel montre au plus 256 couleurs par image ; le plan demande que leur choix soit **maison**. La première version (« median cut » sur les couleurs exactes) prenait 11 à 46 ms par image : assez pour une photo, pas pour un film, qui arrivait dans xterm avec près d'une seconde de retard.
- **Décision :** jusqu'à 256 couleurs, elles sont gardées telles quelles. Au-delà, les points sont comptés par nuance (6 bits par canal), le groupe **le plus inégal** est coupé à sa moyenne jusqu'à en avoir 256, et chaque couleur est la moyenne exacte de ses points. Chaque bande de 6 lignes est dessinée en une seule lecture, et les tables servent d'une image à l'autre. Rien ne dépend de l'ordre des points à égalité : même image, mêmes octets.
- **Mesuré**, avant → après : fractale 23 → 3,3 ms et 30,9 → 36,9 dB ; dégradé 46 → 1,9 ms à qualité égale (47,8 dB) ; mire 11 → 2,6 ms et 43,3 → 46,4 dB ; écran de 1920 × 1080 81 → 17 ms et 39,3 → 46,3 dB.

## ADR-0017 — Secret TOTP chiffré au repos (XChaCha20-Poly1305), sécurité non différée
- **Date :** 2026-12-22 · **Milestone :** M2
- **Contexte :** §11 exige « secret chiffré au repos » ; la latitude de dérogation du brief ne couvre **jamais** la sécurité/crypto. Stocker le secret TOTP en clair serait une faiblesse.
- **Décision :** `ova-auth::secretbox` scelle le secret TOTP avec **XChaCha20-Poly1305** (AEAD loué, `chacha20poly1305`), nonce 24 o aléatoire préfixé. Le serveur détient une **clé maître** 32 o (générée une fois, fichier à permissions restreintes — mis en place en phase serveur). `open` échoue sur clé fausse / altération / troncature.
- **Justification :** on honore l'exigence de sécurité dès M2 plutôt que de la reporter (interdit). Crypto **louée**, pas maison. `SecretKey` a un `Debug` qui masque la clé. (Les mots de passe sont en Argon2id PHC ; tokens/codes en hash blake3 — jamais de secret réversible en base à part le secret TOTP, qui est donc chiffré.)

## ADR-0018 — Encodages maison (hex, base32) pour tokens et codes — pas de la crypto
- **Date :** 2026-12-22 · **Milestone :** M2
- **Contexte :** les tokens (hex) et codes de secours (base32 lisible) ont besoin d'un encodage texte déterministe.
- **Décision :** petits encodeurs hex (`token`) et base32 Crockford sans glyphes ambigus (`recovery`) écrits main. L'**aléa** vient du CSPRNG de l'OS (`rand::rngs::OsRng`) et le **hachage** de blake3 ; seuls le transport texte des octets est maison.
- **Justification :** même esprit qu'ADR-0013 — un encodage de présentation n'est pas un codec/crypto interdit. Garde le code typable (codes de secours) et déterministe, sans dépendance supplémentaire (`data-encoding`).

## ADR-0019 — Transport QUIC : quinn + rustls, provider `ring`, certificat épinglé en dev
- **Remplacée par l'ADR-0047** pour la bibliothèque de cryptographie, et par l'ADR-0041 pour l'identité du serveur.
- **Date :** 2026-12-22 · **Milestone :** M2
- **Contexte :** §8 impose QUIC (TLS 1.3, flux multiplexés, datagrammes) ; il faut du TLS **sans jamais accepter un certificat inconnu aveuglément**, mais sans CA en dev.
- **Décision :** `ova-net` = `quinn` 0.11 + `rustls` 0.23 avec le provider **`ring`** (pas de toolchain C, contrairement à aws-lc-rs ; `default_provider` est `#[deprecated]` seulement pour l'absence de KEX post-quantique, hors périmètre M2). ALPN `ova/1`. En dev, le serveur génère un certificat auto-signé (`rcgen`) et le client **épingle ce certificat exact** via un `ServerCertVerifier` maison (comparaison DER ; les signatures restent vérifiées par le provider). `ControlStream` délimite les trames `ova-proto` sur un flux QUIC bi-directionnel fiable. Le plan média (datagrammes) viendra en M5.
- **Justification :** sécurité réelle (TLS 1.3 + identité épinglée) sans infrastructure CA ; un vrai déploiement remplace le certificat épinglé par un certificat émis par une CA. Test loopback vert + test « épingle incorrecte → refus ». `ring` garde le build portable Win/Linux sans dépendance système.

## ADR-0020 — `ova-server` : SQLite (`rusqlite`) + Hub mémoire, logique autoritaire
- **Date :** 2026-12-22 · **Milestone :** M2
- **Contexte :** le serveur doit persister comptes/sessions/DM/messages et router présence + messages en temps réel, tout en restant l'**autorité** (le client n'est jamais cru).
- **Décision :** état scindé en deux. (1) **Durable** : `db.rs` sur **`rusqlite`** (SQLite *bundled*, zéro dépendance système, portable Win/Linux) — **déviation encadrée** vs `sqlx` cité au §8 (voir ci-dessous). Une `Connection` sous `Mutex`, chaque requête exécutée sur un thread bloquant via `spawn_blocking` : le réacteur async n'est jamais bloqué. (2) **Chaud** : `hub.rs`, table `ConnId → (UserId, outbox)` + index `UserId → {ConnId}`, d'où la présence (en ligne ⇔ ≥ 1 connexion vivante) sans toucher la base. `service.rs` porte toute la logique (machine d'états d'auth `Anon → AwaitingTotp → Authed`, vérifs d'appartenance DM, fan-out présence). Argon2 (coûteux CPU) passe aussi par `spawn_blocking`.
- **Déviation (droit §12) vs `sqlx`/Postgres :** `rusqlite` au lieu de `sqlx` pour M2 — bénéfice réel et démontrable (pas de `DATABASE_URL` à la compilation, pas de serveur externe en dev, SQLite *bundled* => un seul binaire portable), tous les critères restants respectés (DoD, perf, sécurité, pas de crypto maison, multiplateforme). Le §8 (Postgres + pool à l'échelle) reste la cible : l'API de `db.rs` est volontairement étroite et typée pour permettre la bascule. Ne touche **pas** à la sécurité/crypto/vie privée.
- **Outbox borné :** chaque connexion a une file `tokio::mpsc` **bornée** (`OUTBOX_CAPACITY`) drainée par une tâche d'écriture ; le flux de contrôle est *splitté* (`ControlWriter`/`ControlReader`) pour entrelacer pushes serveur et réponses. Si un consommateur décroche, le push est **abandonné** (pas de croissance mémoire) — le message étant persisté, le client le récupère via l'historique à la reconnexion. C'est la lecture « backpressure bornée » du §8 pour M2.
- **Mailer dev + vérif. e-mail activée par défaut :** `mailer.rs` abstrait l'envoi ; en dev/test `DevMailer` journalise le jeton et le mémorise (les tests complètent la vérification). SMTP réel (`lettre`) différé (capacité présente, pas court-circuitée). `OVA_REQUIRE_EMAIL` est **activé par défaut** (secure-by-default) et surchargé par variable d'environnement — politique de déploiement, pas une suppression de capacité.
- **Limitation de débit minimale :** compteur d'échecs par connexion (`MAX_FAILS`) sur login/TOTP → `RateLimited`. Suffisant pour M2 ; une limitation globale (par IP/compte) viendra avec la montée en charge.
- **Justification :** sépare proprement le chaud (mémoire, latence) du durable (SQLite), garde la logique testable hors réseau (4 tests de flux `service_flow` : DM à deux, 2FA + codes de secours, barrière e-mail, présence) et respecte le principe « écrire nos différenciateurs, louer la justesse banale ».

## ADR-0021 — Montée `rusqlite` 0.41 pour fermer RUSTSEC-2026-0459 (avis de sécurité jamais ignoré)
- **Date :** 2026-12-22 · **Milestone :** M2
- **Contexte :** `cargo deny check` (porte de release obligatoire, §0) a signalé **RUSTSEC-2026-0459** / CVE-2026-119375 : le SQLite *bundled* par `libsqlite3-sys 0.30` (via `rusqlite 0.32`) est < 3.54.0 et peut renvoyer de la mémoire de page-cache non initialisée via un fichier `-wal` frère forgé.
- **Décision :** monter à **`rusqlite 0.41`** (embarque `libsqlite3-sys 0.39`, SQLite ≥ 3.54.1, corrigé). L'avis **n'est pas** mis en liste d'exceptions : la latitude d'ingénierie (ADR-0002/§12) « ne couvre JAMAIS la sécurité, la crypto, la vie privée ». Toolchain 1.100 ≫ MSRV 1.89 exigé par `rusqlite 0.41`.
- **Conséquence :** `rusqlite 0.41` a **retiré** les impls `ToSql`/`FromSql` pour `u64`/`usize` (l'entier natif SQLite est `i64`). Les ids protocolaires (`UserId`/`DmId`/`MessageId`, `u64`) traversent désormais la frontière via `sql_id(u64)->i64` et `id_col(row, idx)->u64` dans `db.rs` (ids de ligne petits et positifs, loin du bit de signe). `cargo deny` repasse au vert (`advisories ok`).
- **Justification :** une correction de sécurité prime sur le confort d'API ; la conversion au bord est explicite, localisée et sans perte pour des ids positifs.

## ADR-0022 — Frontière corps/cadrage du plan de contrôle + modèle de session client
- **Date :** 2026-12-22 · **Milestone :** M2
- **Contexte :** `ova-net` (`ControlWriter`/`ControlReader`) **cadre** déjà chaque message (longueur + version + genre) sur le flux QUIC fiable. `ova-proto::encode_control` cadrait **aussi**. Les faire se suivre produit un **double-cadrage** : le pair décode le cadre externe puis tente de désérialiser (postcard) des octets eux-mêmes cadrés → « Hit the end of buffer ». Révélé par le test de bout en bout (les tests de service contournent le réseau, le test loopback `ova-net` utilisait des octets bruts : aucun ne l'attrapait).
- **Décision :** séparer nettement les deux couches. `ova-proto` expose `encode_payload`/`decode_payload` = **corps postcard seul** (sans cadre) ; `encode_control`/`decode_control` = message **auto-cadré** pour un flux brut (+ `FrameDecoder`). Le plan de contrôle (client `net.rs`, serveur `run.rs`) envoie/déchiffre des **corps** via `encode_payload`/`decode_payload` et laisse `ova-net` cadrer. Un seul niveau de cadrage, détenu par le transport.
- **Modèle de session client :** `ova-client::net::{Transport, Session}`. `Transport` garde l'endpoint client épinglé et rouvre une `Session` à la demande (base de la reconnexion). Une `Session` possède un flux de contrôle *splitté* : tâche d'écriture (draine les `ClientMsg`) + tâche de lecture (décode les `ServerMsg` vers une boîte de réception). L'application est une **boucle d'événements** sur `recv()` : réponses directes **et** pushes serveur (nouveaux messages, présence) arrivent sur le **même flux ordonné** — pas d'identifiants de requête en M2 (le protocole n'en porte pas) ; `request()` n'est sûr que pendant la poignée de main pré-login (aucun push), sinon `recv_until` saute les pushes. C'est la forme naturelle pour un TUI.
- **Justification :** une seule autorité de cadrage élimine toute une classe de bugs ; le modèle boucle-d'événements évite d'inventer une corrélation requête/réponse non portée par le protocole. Prouvé par 3 tests de bout en bout sur QUIC (DM à deux, 2FA, reconnexion) = DoD M2.

## ADR-0023 — `ova-store` : CAS BLAKE3, écriture vérifiée, GC par balayage, preuve de possession
- **Date :** 2026-12-22 · **Milestone :** M3
- **Contexte :** §3 veut une dédup par contenu (une seule copie physique) **sans** créer d'oracle d'existence cross-utilisateur, avec comptage de références + GC.
- **Décision :** `ova-store::BlobStore` détient les **octets** ; clé = BLAKE3-256 hex (hachage **loué** à `blake3`, la dédup/preuve/GC sont à nous). Écriture **vérifiée par hash** (octets ≠ clé annoncée ⇒ rejet) et **atomique** (fichier temporaire + `rename`). Disposition `root/blobs/<aa>/<bb>/<hash>`. **Preuve de possession** (`issue_challenge`/`verify_possession`) : le serveur demande une fenêtre aléatoire du contenu ; seul un détenteur des octets répond, donc le « skip upload » ne révèle pas l'existence (comparaison en temps constant via l'égalité `blake3::Hash`).
- **Refcount & GC :** le **refcount est autoritaire dans la base** (ligne `Blob(hash, size, mime, refcount)`, §2) ; le store expose `sweep(live)` qui supprime physiquement tout blob absent de l'ensemble vivant calculé par le serveur (refcount > 0, après délai de grâce côté serveur). C'est la lecture de « ova-store = CAS + refcount GC » (§4) : le mécanisme de GC est ici, la politique (refcount, grâce) dans le serveur.
- **Portée M3 :** écriture en mémoire tampon entière + hachage global (fichiers/images modestes). Le **streaming** sur flux QUIC dédié et le **chunking défini par contenu (FastCDC)** pour la dédup partielle des gros fichiers sont des évolutions documentées (§3), non requises par la DoD M3.
- **Justification :** gagne le disque sans l'oracle (le piège de §3), garde le store pur (octets + preuve + balayage) et testable hors réseau (7 tests : dédup/idempotence, rejet de hash, introuvable, preuve de possession, GC). Séparation nette octets (store) / métadonnées+refcount (base).

## ADR-0024 — Cible de message générique `MessageTarget` (DM | salon) pour une seule voie de messagerie
- **Date :** 2026-12-22 · **Milestone :** M3(B)
- **Contexte :** M2 ne connaissait que les DM (`ChatMessage { dm }`, `SendMessage { dm }`). M3 ajoute les salons de serveur ; il fallait choisir entre dupliquer la messagerie (DM vs salon) ou l'unifier.
- **Décision :** un seul type `MessageTarget { Dm(DmId), Channel(ChannelId) }` porté par `ChatMessage.target`, `SendMessage.target`, `History.target`, `HistoryPage.target`. En base, `messages(target_kind, target_id, …)` (0 = DM, 1 = salon) avec index `(target_kind, target_id, id)` ; `insert_message`/`history` prennent un `MessageTarget`. Un seul chemin d'autorisation (`authorize_post`) résout l'ensemble de livraison : participants pour un DM, membres pour un salon.
- **Justification :** une seule voie de code pour l'envoi/l'historique/la livraison (moins de surface de bugs), extensible (fils, annonces) sans nouveau verbe de protocole. Le `target` voyage avec chaque message, donc le client route sans état côté réception.
- **Déviation encadrée :** réécriture d'une table M2 (`messages`) sans migration — acceptable en pré-version (base de dev recréée) ; une vraie migration viendra avant toute donnée réelle. **N'affecte ni la sécurité ni la vie privée.**

## ADR-0025 — Moteur de permissions autoritaire : union de rôles, `@everyone`, propriétaire = tout, anti-escalade
- **Date :** 2026-12-22 · **Milestone :** M3(B)
- **Contexte :** §1.4 exige rôles & permissions **autoritaires côté serveur**, avec contournement `ADMINISTRATOR`, sans jamais faire confiance au client (la latitude de déviation **ne couvre jamais** le contournement des permissions).
- **Décision :** `Permissions(u64)` (champ de bits, §7) ; résolveur unique `Db::effective_permissions(server, user)` = `all()` pour le propriétaire, sinon **union** des permissions des rôles assignés (dont `@everyone`, créé et assigné à chaque membre, qui porte la base : voir salon, écrire, joindre, parler). Toute vérification passe par `Permissions::allows` (où `ADMINISTRATOR` satisfait tout). Chaque handler de gestion (salons, rôles, invitations) exige la permission correspondante côté serveur ; un non-membre reçoit `Forbidden`.
- **Anti-escalade de privilèges :** on ne peut **ni créer un rôle** accordant des permissions qu'on n'a pas soi-même (`mine.allows(demandées)`), **ni assigner un rôle** dont les permissions dépassent les siennes. Le propriétaire (tout) et les admins passent ; les autres sont bornés au sous-ensemble qu'ils détiennent. Testé (`guilds_roles_and_permissions_are_enforced`) : membre `@everyone` refusé sur salon/rôle, promu `mod` (MANAGE_CHANNELS) il crée un salon mais reste refusé sur les rôles, non-membre refusé en lecture.
- **Justification :** modèle simple et sûr (union additive + contournement admin), impossible d'élever ses droits via l'API, entièrement décidé côté serveur. **Choix de sécurité — hors du droit de déviation.**
- **Portée M3(B) :** pas encore de surcharges par salon (autoriser/refuser par salon), pas de hiérarchie de rôles au-delà de la position ; évolutions documentées, non requises par la DoD.

## ADR-0026 — DM de groupe : réutilisation du modèle DM N-aire, aucune table nouvelle
- **Date :** 2026-12-22 · **Milestone :** M3(C)
- **Contexte :** §1 veut des DM de groupe en plus des DM 1-1. La table `dm_participants` est déjà N-aire et `dms` porte déjà `is_group`/`name` (prévus dès M2).
- **Décision :** un DM de groupe est une ligne `dms(is_group = 1, name)` avec ≥ 3 participants. `CreateGroup { name?, members }` crée le groupe (créateur ajouté d'office, membres dédupliqués, chacun doit exister) ; `GroupCreated { dm, name, participants }` est **poussé à chaque participant** (confirmation directe au créateur + push Hub aux autres en ligne). L'envoi, l'historique et la livraison passent par le **chemin DM existant** (`MessageTarget::Dm`, fan-out sur `dm_participants`) — aucune voie de code nouvelle.
- **Bornes (fail-closed) :** au moins un autre membre, au plus 50, nom ≤ 100 caractères (vide ⇒ sans nom) ; un non-participant reçoit `NotFound` (pas de fuite d'existence de la conversation). Testé (`group_dm_delivers_to_every_participant`).
- **Justification :** le modèle N-aire rendait le 1-1 et le groupe identiques côté livraison ; livrer le groupe ne coûte qu'un verbe de création. Extensible (ajout/retrait de membres, renommage) sans refonte.

## ADR-0027 — Pièces jointes : poignée de main CAS (offre → défi de possession | téléversement → prêt)
- **Date :** 2026-12-22 · **Milestone :** M3(D)
- **Contexte :** §3 veut l'envoi de fichiers/images avec dédup par contenu (CAS) **sans** oracle d'existence, avec comptage de références et GC. `ova-store` (M3(A)) détient déjà les octets + preuve de possession + balayage ; il fallait le câbler au serveur et attacher le contenu aux messages.
- **Décision — la poignée de main :** `AttachOffer { hash, size, mime, name }` →
  - blob **absent** ⇒ `AttachNeedUpload { hash }` ; le client `AttachUpload { hash, bytes }`, le store **vérifie le hash** à l'écriture.
  - blob **présent** ⇒ `AttachChallenge { hash, offset, len }` ; le client renvoie les octets de la fenêtre via `AttachProof { hash, window }`. Le serveur vérifie en temps constant. **Jamais** « je l'ai déjà » en clair : le « skip upload » exige la preuve de possession, donc n'est pas un oracle (§3).
  - succès (téléversement **ou** preuve) ⇒ `AttachReady { hash }` et le hash est **déverrouillé pour cette connexion** (`ConnState.unlocked`).
- **Référencement autoritaire :** `SendMessage.attachments` n'est accepté que si chaque hash est déverrouillé pour la connexion (sinon `Protocol`) ; la **taille est reprise du store** (le client ne la dicte pas), `name`/`mime` sont consultatifs (tronqués). En salon, joindre exige `ATTACH_FILES` en plus de `SEND_MESSAGES`. `ChatMessage.attachments` voyage avec le message et l'historique.
- **Refcount & GC :** table `blobs(hash, size, mime, refcount)` (refcount **autoritaire**, ADR-0023) + `message_attachments(message_id, hash, …)`. Référencer incrémente le refcount (`ON CONFLICT … refcount+1`) ; `Service::sweep_blobs` calcule l'ensemble vivant (`refcount > 0`) et appelle `BlobStore::sweep`. Testé (`attachment_handshake_dedups_and_gcs`) : offre neuve → téléversement ; **renvoi identique → défi → preuve → 0 octet téléversé** ; un tiers sans les octets échoue à la preuve (`Forbidden`) ; un blob orphelin est collecté, le blob référencé survit.
- **Bornes (fail-closed) :** ≤ 10 pièces/message, ≤ 32 Mio/blob (tampon entier en M3 ; **streaming sur flux QUIC dédié** = évolution documentée, non requise par la DoD) ; écriture lourde en `spawn_blocking` pour ne pas bloquer l'exécuteur async.
- **Justification :** gagne le disque (une copie physique partagée) sans trahir l'existence, tout décidé côté serveur (déverrouillage par connexion, taille vérifiée, permissions). **Choix de sécurité/vie privée — hors du droit de déviation.**

## ADR-0028 — Pipeline de lecture maison derrière un joint `FrameSource` ; FFmpeg sous *feature*

> Remplacée par l'ADR-0038.

- **Date :** 2026-12-22 · **Milestone :** M4
- **Contexte :** §0 impose « on loue les codecs, on écrit la cadence » ; la DoD M4 veut une lecture fluide bornée avec son synchro (vidéos/GIF). L'environnement de build **n'a pas** les bibliothèques FFmpeg natives.
- **Décision :** tout décodeur passe par un **joint unique** `FrameSource` (pull, frames RGBA horodatées). Le différenciateur — `Player` (file de décodage anticipé **bornée** → mémoire constante ; sélection **drop-late** → fluidité), `PlaybackClock` (temps média depuis une entrée monotone **abstraite**, donc testable), `AudioRing` + `AudioClock` (**maître de synchro A/V** à l'échantillon près) — est **écrit par nous** et indépendant du codec. Décodeur livré : `GifSource` (LZW **loué** à `gif`, pur-Rust ; compositing/disposition/timeline à nous).
- **FFmpeg = joint sous `--features ffmpeg` (désactivé par défaut) :** il lie les libs FFmpeg système et implémentera le **même** `FrameSource`. Par défaut, la pipeline **compile et se teste sans dépendance native**, et `cargo deny` ne voit pas la chaîne `ffmpeg-sys` tant que la feature est éteinte.
- **Déviation encadrée :** la DoD mentionne FFmpeg ; on livre la pipeline complète + un **vrai** décodeur loué (GIF) derrière le joint, FFmpeg restant à activer quand les libs sont présentes. **Ne touche ni la sécurité, ni la crypto, ni la vie privée** — dans le périmètre du droit de déviation (§0).
- **Justification :** prouve la DoD (fluide/borné/synchro) dès maintenant sur un vrai média, garde `ova-media` pur (zéro `unsafe` sans feature), et rend l'ajout de FFmpeg (ou openh264/dav1d) mécanique — une impl de trait, zéro changement au `Player`. Couches respectées : `ova-media` ne dépend que de `core` + crates loués (pas de `ova-term`).

## ADR-0029 — Voix temps réel : plan média QUIC (datagrammes) + SFU qui *forward sans transcoder*
- **Date :** 2026-12-22 · **Milestone :** M5
- **Contexte :** §0 impose d'écrire nous-mêmes le différenciateur temps réel (le SFU média, la cadence de lecture) et de louer le codec (Opus). La DoD M5 veut des **appels de groupe < 150 ms**. Il faut un transport média distinct du plan de contrôle fiable, et un relais serveur qui passe à l'échelle d'un appel de groupe.
- **Plan média = datagrammes QUIC (non fiables, non ordonnés).** `ova-net` expose `send_datagram`/`recv_datagram`/`max_datagram_size` sur `Connection`. On **ne retransmet pas** : pour l'audio, un paquet en retard est pire qu'un paquet perdu. Un datagramme trop grand **échoue vite** (`NetError::Datagram`) au lieu d'être fragmenté — au client de paquétiser sous `max_datagram_size`. Le plan de contrôle (comptes, salons, permissions) reste sur le **stream fiable** ; les deux coexistent sur la même connexion.
- **Cadrage média maison (`MediaPacket`, `ova-media`) :** `[u8 stream][u8 flags][u16 seq][u32 timestamp][payload]`, big-endian, 8 octets d'en-tête ; le `payload` est le flux du **codec loué**, opaque au serveur. C'est notre framing (§0), la sérialisation du contenu reste au codec.
- **Jitter buffer maison (`JitterBuffer`) :** réordonnancement par séquence étendue 64 bits (gère le wrap 2^16), amorçage à `target_depth`, **cap dur** `max_depth` (borne mémoire ET latence), dissimulation de perte (le playout **ne bloque jamais** sur un trou). Réglage voix : amorce à 2 paquets ⇒ **~40 ms** de latence ajoutée en régime permanent (2 × 20 ms), bien sous le budget 150 ms ; cap à 50 (~1 s) pour les cas pathologiques seulement.
- **SFU qui forward sans transcoder (`VoiceRooms` + `MediaHub`, `ova-server`) :** le serveur **relaie** le datagramme d'un locuteur vers les **autres** participants du même salon vocal, tel quel. La décision « peut être entendu » (permission `SPEAK` + non-muté) est résolue **une fois à la jonction** et mise en cache par connexion : le chemin par paquet (`forward_targets`) est une **recherche en table**, jamais une requête base. `JoinVoice` exige un salon **vocal** + permission `CONNECT` (autoritaire). Outbox média **borné** par connexion, *loss-tolerant* (drop sur file pleine, jamais de croissance mémoire ni de latence).
- **Codec = joint `VoiceCodec` ; Opus sous *feature* (comme FFmpeg, ADR-0028).** Livré : `PassthroughCodec` (PCM i16 LE, pur-Rust) pour faire tourner **toute** la voie sans lib native. L'env de build n'a pas `libopus` ; `audiopus` viendra derrière `--features opus`, même joint, zéro changement au SFU ni au jitter buffer.
- **Justification / DoD :** `m5_voice_call.rs` prouve bout-en-bout sur **QUIC réel** un appel à 3 : les datagrammes d'Alice sont **fanout** par le SFU vers Bob **et** Carol (pas de retour à l'émettrice), rejoués **dans l'ordre et intacts** via le jitter buffer, latence ajoutée **≤ 150 ms** (asserté). Le PCM non compressé étant volumineux, le test utilise la bande étroite (8 kHz, 160 éch. = 20 ms ⇒ 1 datagramme) ; Opus ferait tenir le 48 kHz sous la même limite — la pipeline autour est identique. Couches respectées (`ova-media` ne dépend que de `core` + loués ; le SFU ne lit jamais le `payload`). **Ne touche ni la sécurité, ni la crypto, ni la vie privée** : `SPEAK`/`CONNECT` restent autoritaires côté serveur.

## ADR-0030 — Vidéo (caméra/écran) : joint codec + fragmentation sur le plan média + SFU au courant du flux
- **Date :** 2026-12-22 · **Milestone :** M6
- **Contexte :** §0 — on loue le codec vidéo, on écrit la pipeline. La DoD M6 veut caméra + écran **visibles chez les pairs** avec **dégradation propre**. L'env de build n'a ni caméra, ni serveur d'affichage, ni codec vidéo natif ; et une frame encodée dépasse de loin un datagramme QUIC.
- **Joint `VideoCodec` ; `RawVideoCodec` pur-Rust livré (comme Opus/FFmpeg sous feature).** `encode(&Frame) -> payload` / `decode(payload) -> Frame`. `RawVideoCodec` porte le RGBA **sans perte** derrière un en-tête w/h/pts (toute frame est une keyframe), ce qui fait tourner toute la voie sans openh264/libvpx. Caméra (`nokhwa`) et écran (`scap`) seront de simples backends **`FrameSource`** (le joint M4) sous feature — zéro changement à la pipeline.
- **Fragmentation maison (`VideoPacketizer` / `VideoReassembler`, `ova-media`).** Une frame encodée est découpée en paquets `MediaStream::Video` ; un **en-tête de fragment `[u16 index][u16 count]`** vit **dans** le payload du `MediaPacket`, donc le SFU le garde opaque. Réassemblage par `timestamp` : gère réordre et doublons, et surtout la **perte** — contrairement à l'audio (dissimulation), une frame à qui manque un fragment est **indécodable**, donc on la **jette** et une keyframe récupère l'image. Mémoire **bornée** (frames en vol plafonnées ; une frame plus ancienne que la dernière complétée est abandonnée).
- **SFU au courant du flux (`ova-server`).** Partager l'écran ne doit pas dépendre du micro. Le relais lit **uniquement la balise de flux** (octet 0 de l'en-tête transport, via `MediaPacket::peek_stream`) — pas le payload — pour filtrer par flux : audio = `SPEAK` + micro non muté ; vidéo = source active (`SetVideo{Camera|Screen}`) ; flux inconnu suit la règle audio (fail-safe). L'état par siège (`camera`/`screen`) est reflété dans le roster `VoiceState`. `ova-server` dépend désormais d'`ova-media` (autorisé : « server → media? » §4), seulement pour lire la balise.
- **Déviation encadrée :** matériel + codecs vidéo natifs absents → on livre **toute** la pipeline (capture `FrameSource` → encode → fragmentation → relais → réassemblage → décode → compositing terminal) derrière les joints, avec un codec réel pur-Rust ; `nokhwa`/`scap`/openh264 s'activeront sous feature quand le matériel/les libs seront là. **Ne touche ni la sécurité, ni la crypto, ni la vie privée.**
- **Justification / DoD :** `service_flow.rs::screen_share_reaches_every_peer_and_degrades_gracefully` prouve, via le **vrai SFU** (en processus) : Alice partage l'écran ; sa frame (fragmentée sur plusieurs datagrammes) est relayée à Bob **et** Carol, **réassemblée intacte**, décodée, et **compositée en RGB prêt pour le terminal** ; une frame à qui on retire un fragment est **jetée** (pas de corruption) et la keyframe suivante récupère l'image. La vidéo d'une Alice **mutée** passe quand même (test unité + service) — micro et caméra sont indépendants.

## ADR-0031 — Permissions par salon : overrides allow/deny empilés sur l'union de rôles
- **Date :** 2026-12-22 · **Milestone :** M7
- **Contexte :** §0 — les permissions sont autoritaires et ne sont **jamais** contournées. Jusqu'ici (ADR-0025) les permissions étaient à l'échelle du **serveur** (union des rôles, propriétaire = tout, bypass admin). Il faut pouvoir restreindre/élargir **par salon** (ex. un salon vocal réservé, un salon en lecture seule) sans multiplier les rôles.
- **Décision — overrides par salon, ordre type Discord.** Table `channel_overrides(channel_id, target_kind, target_id, allow, deny)` ; cible = rôle (0) ou membre (1). `effective_in_channel(channel, user)` part de la **base** (union des rôles à l'échelle serveur) puis applique, dans l'ordre : (1) override **@everyone**, (2) **union** des overrides des rôles du membre, (3) override **membre**. Chaque étape = `with_override(allow, deny)` = `(p & !deny) | allow` — **allow gagne** sur deny au même bit (`Permissions::with_override`, testé en unité côté proto). Propriétaire et `ADMINISTRATOR` ⇒ tout, **avant** application des overrides (un admin ne peut pas être verrouillé dehors).
- **Autorité + anti-escalade.** Gérer un override exige `MANAGE_ROLES` **dans le salon** (résolu avec overrides). On ne peut poser un bit (`allow` **ou** `deny`) qu'on ne détient pas soi-même (`mine.allows(allow ∪ deny)` ; `ADMINISTRATOR` satisfait tout) — donc un modérateur ne peut pas s'octroyer `ADMINISTRATOR` via un override. Normalisation : `deny := deny \ allow` (un bit ne peut être à la fois accordé et refusé). Reste autoritaire côté serveur : rien n'est délégué au client.
- **Portée appliquée.** `authorize_post` (salons) et `join_voice` passent au calcul **par salon** (rétro-compatible : sans override, `effective_in_channel == effective` serveur). `JoinVoice` exige `CONNECT`-dans-le-salon ; `SPEAK`/`VIDEO`-dans-le-salon sont résolus **une fois à la jonction** et cachés par siège (le relais ne touche jamais la base par paquet). **Corrige aussi une lacune M6 :** `SetVideo` est désormais gated sur la permission `VIDEO` (bit déjà défini) ; `VIDEO` est ajouté au rôle `@everyone` par défaut (partage autorisé par défaut, refusable par override).
- **Justification / DoD :** `service_flow.rs::channel_permission_overrides_layer_on_roles` prouve : post autorisé par défaut → **deny `SEND_MESSAGES` @everyone** bloque → **allow membre** rétablit (le membre gagne sur le rôle) ; **deny `CONNECT` @everyone** bloque un `JoinVoice` ; `MANAGE_ROLES` requis ; **anti-escalade** (un porteur de `MANAGE_ROLES` ne peut pas accorder `ADMINISTRATOR`, mais peut accorder un bit qu'il détient) ; `list` renvoie les overrides. **Ne touche ni la sécurité, ni la crypto, ni la vie privée** — au contraire, renforce l'autorité des permissions.

## ADR-0032 — Configuration client : TOML loué, thèmes nommés, keymap en données
- **Date :** 2026-12-22 · **Milestone :** M7
- **Contexte :** la finition (§13 M7) demande thèmes, keybindings et config. Le format d'un fichier de config est une **correction banale** (§0) : on la loue.
- **Décision :** fichier **TOML** (`toml` + `serde`, loués) → `ova_client::Config { server{address, server_name, cert_pin_hex}, theme, keys }`. Le **sens et la validation** sont à nous : `validate()` vérifie l'adresse (`SocketAddr`), le `server_name`, l'hex du pin, le nom de thème et chaque override de touche **avant** que le reste du client ne consomme la valeur. Les champs manquants retombent sur `Default` (`#[serde(default)]`).
- **Thèmes :** palette dans `ova-ui` (`Theme::{dark,light,high_contrast}` + `by_name` + `THEME_NAMES`) ; la config n'en nomme qu'un.
- **Keymap = données, pas rendu :** `Keymap` associe `Key` (accord analysé : `ctrl+c`, `enter`, `A`→`shift`+`a`) → `Action` (quit, send, next-channel, toggle-mute/camera/screen…). Défauts fournis ; les overrides de l'utilisateur **déplacent** l'action (libèrent l'ancienne touche). La boucle TUI (à venir) traduira l'entrée terminale en `Key` puis cherchera l'action — testable sans terminal.
- **Portée :** aucune incidence sécurité/crypto/vie privée (pin stocké tel quel, à charge du provisioning TOFU de M2). `cargo deny` reste vert avec l'arbre `toml`.

## ADR-0033 — Distribution : binaire unique par OS ; auto-update **différé** (signatures exigées)
- **Remplacée par l'ADR-0039** : la chaîne de publication signée existe, et la mise à jour avec elle. Le profil `release` ne s'arrête plus à la moindre panique (ADR-0038).
- **Date :** 2026-12-22 · **Milestone :** M7
- **Contexte :** §13 M7 veut un packaging binaire unique/OS et un auto-update. L'environnement de build ici n'a pas les toolchains de cross-compilation ni de secrets de signature ; on ne peut donc ni vérifier un cross-build Windows, ni livrer un updater digne de confiance.
- **Décision (livré) :** profil `release` déjà en place (M0) — `lto="thin"`, `codegen-units=1`, `panic="abort"`, `strip=true` → un **binaire unique** par crate bin (`ova`, `ova-server`), statique côté SQLite (bundled) et TLS (ring, pas de toolchain C requis). Cibles visées : `x86_64-unknown-linux-musl` (binaire Linux autoportant) et `x86_64-pc-windows-msvc` (§16). Docs utilisateur : `docs/CONFIG.md`.
- **Décision (différé, avec raison) :** l'**auto-update n'est PAS implémenté**. Un updater télécharge et exécute du code : il **doit** vérifier une **signature** sur un canal de confiance (clé publique embarquée, artefacts signés, anti-rollback). C'est de la sécurité — donc hors du « droit de déviation » (§0) et à ne jamais bâcler. Le livrer sans infrastructure de signature serait une faille ; on l'ajoutera quand la chaîne de release signée existera. En attendant : mise à jour par remplacement manuel du binaire.
- **Portée :** aucune incidence crypto/vie privée. Le choix de différer **protège** l'utilisateur plutôt que d'exposer un chemin d'exécution de code non vérifié.

## ADR-0034 — Voix : Opus et traitement du son en Rust pur

**Contexte.** Le brief propose `audiopus` ; toutes les liaisons vers libopus
demandent `cmake` et une chaîne C, contraires au binaire unique.

**Décision.** `opus-pure` pour Opus, `sonora` (chaîne WebRTC) pour l'écho et le
niveau, `nnnoiseless` (RNNoise) pour le bruit et la détection de voix. Le tampon
de réception, le rattrapage et le mélange restent les nôtres.

**Vérifié.** Codage et décodage croisés avec une traduction de libopus 1.3.1 :
décodeurs identiques à plus de 140 dB sur la plupart des flux, 21 à 24 dB sur
ceux de notre encodeur entre 24 et 48 kb/s. 900 000 paquets hostiles sans
plantage. Écho seul sur parole de synthèse : 0 à 80 paquets envoyés sur 671.
Coût mesuré : moins de 0,2 ms pour 10 ms de son.

**Réglage changé.** L'annuleur suppose d'abord un écho aussi fort que l'original :
au casque, si deux personnes parlent dès le début de l'appel, celle qui a le
casque n'est pas entendue pendant 6 s. On suppose un écho dix fois plus faible et
on prend le détecteur de casque le plus rapide : -2 à -4 dB au lieu de -15 à
-40 dB, et l'écho d'enceintes ordinaires reste ôté dès la première seconde
(-53 dB ; -21 dB s'il est aussi fort que l'original, puis -50 dB).

## ADR-0035 — Vidéo : H.264, avec OpenH264 compilé dans le programme

**Contexte.** Le brief laisse le choix entre `openh264` et `libvpx`. La seconde
demande une bibliothèque installée sur chaque ordinateur.

**Décision.** `openh264`, compilé à partir des sources de Cisco et inclus dans le
binaire. Il faut un compilateur C++ pour construire Ova, rien pour s'en servir. Le
découpage en paquets, la reprise des paquets perdus, le débit et la demande d'images
complètes restent les nôtres.

**Risque assumé.** Les images décodées viennent d'autres personnes, et c'est du C++
qui les lit, dans le programme lui-même. Pour le limiter : une version récente, la
taille annoncée lue d'abord et refusée si elle est déraisonnable, des flux coupés et
abîmés dans les tests.

**Brevets.** H.264 en a encore dans certains pays. La licence que Cisco paie ne
couvre que les binaires que Cisco distribue, pas celui-ci. Sans conséquence entre
amis ; à regarder avant une diffusion large ou payante.

**Mesuré.** 640 × 360 à 15 images/s et 500 kbit/s : 39,5 dB. Une image de caméra
720p envoyée en 360p : 2 ms pour la réduire, 2,7 pour la coder, 0,7 pour la décoder.
Un écran 1440p envoyé en 1080p : 43 ms pour coder, donc 15 images/s tiennent. Avec
8 % de pertes, plus de 440 images vues sur 450.

## ADR-0036 — Caméras et écrans : ce que chaque système offre

**Contexte.** Le brief nomme `nokhwa` et `scap`. `nokhwa` entraîne `paste`, abandonné
par ses auteurs (RUSTSEC-2024-0436), que notre audit refuse ; sa partie Windows
attend une caméra sans limite de temps et ne prépare le système que sur le premier
fil d'exécution qui s'en sert. `scap` demande libdbus et libpipewire installées.

**Décision.** Les interfaces des systèmes, par des bibliothèques qui n'ont besoin de
rien d'installé :

| | |
|---|---|
| Caméra, Linux | Video4Linux, par `edgefirst-v4l2` |
| Écran, X11 | GetImage, Composite et RandR, par `x11rb` |
| Écran, Wayland | le portail du bureau par `zbus`, les images par `kodecs-pipewire` |
| Caméra, Windows | Media Foundation, par `windows` |
| Écran, Windows | GDI, par `windows` |

`libpipewire` et Media Foundation sont cherchées au moment de s'en servir : sans
elles, tout le reste d'Ova fonctionne, et un message dit ce qui manque.

**Vie privée.** Sous Wayland, c'est le bureau qui demande quoi montrer, à chaque
fois : Ova ne garde aucune autorisation. Partout, une fenêtre se filme seule, sans ce
qui passe devant, et rien ne part avant d'avoir été vu puis validé.

**Conséquence.** Chercher une bibliothèque au moment de s'en servir est impossible
dans un binaire Linux entièrement statique (musl). Le client Linux est donc publié
sous deux formes : une pour les distributions courantes (glibc), qui fait tout, et
une statique, qui fait tout sauf l'écran sous Wayland, et le dit.

**Vérifié.** Caméra virtuelle du noyau (`vivid`) dans une machine virtuelle ; X11
jusqu'en 4K ; Wayland avec sway et avec le compositeur de GNOME, dont le refus et
l'arrêt depuis le bureau ; Windows sous Wine, avec un film à la place de la caméra.
**Pas vérifié** : une vraie caméra, un vrai Windows, KDE.

## ADR-0037 — Les films avancent au pas du terminal

**Contexte.** Un terminal lit nos octets à sa vitesse : 160 Mo/s pour kitty, 20 pour
Konsole, bien moins à travers un réseau. Écrire plus vite qu'il ne montre remplit des
tampons : le film prend du retard, et la frappe avec lui.

**Décision.** Après chaque image, Ova demande au terminal s'il a fini (`CSI 5 n`, que
tous ceux que nous connaissons comprennent ; on le vérifie au démarrage). Il n'envoie
la suite qu'une fois la réponse reçue, et c'est l'image du moment qu'il envoie, pas
celle qui attendait. Du temps que cela a pris découlent :

- **la cadence** : après une image, les films laissent passer la moitié de ce temps
  avant la suivante. La frappe a toujours son tour ;
- **la taille** : au-delà de 120 ms, deux fois de suite, les images sont faites plus
  petites, et le terminal les agrandit (kitty, iTerm2). Dès que cela va mieux, elles
  regrandissent.

Le terminal dit aussi la plus grande image sixel qu'il accepte (`CSI ? 2 ; 4 ; 0 S`) :
xterm coupe sans rien dire ce qui dépasse 1000 × 1000 points.

**Mesuré** dans de vrais terminaux, sans carte graphique, pendant qu'un écran de
1920 × 1080 est partagé : l'image a 0,1 s de retard partout (0,9 s dans xterm avant).

| | touche → écran, médiane | 99 % | processeur d'Ova |
|---|---|---|---|
| xterm (sixel) | 1,2 ms | 31 ms | 24 % d'un cœur |
| kitty | 25 ms | 52 ms | |
| Konsole | 18 ms | 46 ms | 19 % |
| foot (sixel) | 30 ms | 65 ms | 25 % |

Sans film : 24 ms dans kitty, 19 dans foot, 1,5 dans xterm, Ova compris : le reste est
leur propre temps.

## ADR-0038 — Les vidéos et les sons des messages : lus ici, ffmpeg en renfort

**Contexte.** Le brief nomme `ffmpeg-next`, et l'ADR-0028 prévoyait de lier FFmpeg. Cela
demande ses bibliothèques, à la bonne version, sur la machine de chacun : plus de binaire
unique, et rien sous Windows sans installation. Lié dedans, il ajouterait plus d'un
million de lignes de C qui liraient, au milieu d'Ova, des fichiers venus des autres.

**Décision.**

- **Ce que les gens s'envoient se lit sans rien installer** : le H.264 des fichiers MP4 et
  MOV par OpenH264, déjà là pour les appels ; le son par `symphonia` (MP3, AAC, Vorbis,
  FLAC, ALAC, WAV, AIFF, dans MP4, Matroska, WebM, Ogg, CAF) et par l'Opus de nos appels.
- **Le reste** — HEVC, VP9, AV1, AVI, Dolby, montages, très grandes images — **passe par le
  programme `ffmpeg`, s'il est installé**. Sinon, on lit ce qu'on peut (le son sans les
  images, par exemple) et on dit ce qui manque et comment l'installer. Il tourne à part :
  ce qu'un fichier lui fait ne nous fait rien. Ova reconnaît lui-même le type du fichier,
  le lui impose, et lui interdit d'ouvrir autre chose : certains formats ne sont que des
  listes d'autres fichiers ou d'adresses du réseau.
- **Les tables des fichiers MP4 sont lues par nous** (`play/mp4.rs`, 700 lignes). Les
  bibliothèques essayées passaient outre la liste de montage : une vidéo raccourcie sur un
  téléphone montrait ce que son auteur avait coupé. Elles réservaient aussi la mémoire
  qu'un fichier leur annonçait.
- **La cadence est à nous** (§0) : ce sont les haut-parleurs qui donnent l'heure, les images
  suivent. Pendant un appel, le son passe par le mélangeur de l'appel, donc par
  l'annulation d'écho.

L'ancien prototype (`Player`, `PlaybackClock`, `FrameSource`, `GifSource`) est retiré.

**Une panique n'est plus la fin de tout.** Les binaires publiés s'arrêtaient à la moindre
panique (`panic = "abort"`). Un fichier abîmé qui en provoque une est maintenant un fichier
illisible (`ova_core::panics`), et rien d'autre ; toute autre panique du client rend le
terminal et arrête le programme, comme avant.

**Contourné dans les bibliothèques.** `symphonia` 0.6.1 : les fichiers MP4 en morceaux, les
sauts dans les WAV compressés, le Vorbis à plus de deux voies. OpenH264 : sa mémoire
s'épuise si on lui réclame ses images avant la fin.

**Vérifié.** Un éclair et un bip à chaque seconde : moins de 40 ms entre ce qui est vu et
ce qui est entendu, y compris après un saut. Images comparées à celles de FFmpeg une à
une. 300 fichiers abîmés par les tests.

## ADR-0039 — Publier et mettre à jour : une liste signée hors ligne

**Contexte.** Le brief veut un programme unique par système et une mise à jour automatique.
Une mise à jour télécharge un programme et le lance : c'est l'endroit d'Ova où une erreur
coûterait le plus cher. L'ADR-0033 l'avait remise à plus tard, faute de signatures.

**Décision.**

- **Ce qui est signé est une liste** : `SHA256SUMS`, dont la première ligne est le numéro de
  version, et les suivantes les sommes de tous les fichiers. Une seule signature couvre
  tout, et le numéro avec : on ne peut pas présenter une ancienne version comme nouvelle.
- **La signature est celle de minisign** (Ed25519), vérifiée par `minisign-verify`, sans
  dépendance. Rien de tout cela n'est écrit par nous, et chacun peut vérifier à la main avec
  un outil qui n'est pas le nôtre. Écarté : les signatures de GitHub et sigstore, qui font
  confiance au compte GitHub ; or c'est lui qu'un voleur aurait.
- **La clé secrète n'est ni dans le dépôt, ni chez GitHub.** GitHub construit et teste ; la
  signature se fait ensuite, sur l'ordinateur de l'auteur. Le programme accepte plusieurs
  clés, le temps d'en changer.
- **Rien ne remplace le programme avant d'avoir fait ses preuves** : signature, version plus
  récente que celle qui tourne, somme du fichier, puis un essai (`ova version`). Le nouveau
  fichier est écrit à côté de l'ancien, et prend sa place d'un seul geste : une coupure de
  courant laisse l'un ou l'autre, jamais un morceau.
- **Personne n'est mis à jour malgré soi.** Ova dit qu'une version est parue ; on l'installe
  d'une touche, et on redémarre quand on veut. Le serveur ne cherche rien tout seul :
  `ova-server maj`.
- **Ce qui sort de l'ordinateur** : au plus une fois par jour, deux petits fichiers demandés
  en HTTPS à l'endroit où les versions sont publiées, par « ova », sans rien dire d'autre.
  `updates = false` arrête cela.
- **Complétée par l'ADR-0052** : Ova regarde maintenant à chaque lancement, et propose aussitôt.

**Construire.** Dans des conteneurs (`dist/paquets.sh`), pour que le résultat ne dépende pas
de l'ordinateur ni n'en montre les chemins. Pour les Linux courants, sur AlmaLinux 8 : la
glibc de 2018, encore entretenue, donc tout ce qui est plus récent convient. Pour les
autres, sur Alpine : un fichier qui n'a besoin de rien (il lui manque l'écran sous Wayland,
ADR-0036). Pour Windows, par GitHub avec les outils de Microsoft, la bibliothèque C dedans.

**Bibliothèques.** `ureq`, petit et sans tâches de fond, avec le TLS que nous avions déjà
(rustls) et les certificats du système ; `minisign` pour signer, dans l'outil de
publication et les tests seulement.

## ADR-0040 — Protocole v2 : des demandes numérotées, un état complet à l'arrivée

**Contexte.** Le protocole de M2 n'avait pas de numéros (ADR-0022) : un client ne savait pas
à quelle demande répondait un message, ni ce qu'il avait manqué pendant une coupure.

**Décision.**

- **Toute demande reçoit une réponse et une seule**, qui porte son numéro. Tout le reste est
  un événement. Le client envoie donc sans attendre, et n'est jamais bloqué par une demande
  lente. C'est vérifié par un programme qui demande n'importe quoi (ADR-0046).
- **Après chaque connexion, le serveur dit tout ce qu'il faut pour commencer** (`Synced`) :
  conversations, serveurs, non-lus, présents, appels. Le client remplace ce qu'il croyait
  savoir, au lieu de rejouer ce qu'il a manqué.
- **Un client trop lent est déconnecté** plutôt que laissé avec un trou dans ce qu'il sait :
  il revient, et reçoit un état complet.
- **Les fichiers ont leurs propres flux**, ouverts avec un ticket reçu en réponse et moins
  prioritaires que les messages : un gros envoi ne retarde personne.
- **La version est annoncée au moment de se connecter.** Un client trop ancien ou trop
  récent est refusé avec l'explication, et peut se mettre à jour.

## ADR-0041 — Reconnaître un serveur, et y revenir vite

**Contexte.** Chacun tient son serveur : il n'a ni nom de domaine ni certificat reconnu.

**Décision.**

- **Le serveur est son empreinte**, comme avec SSH. Un lien `ova://…#empreinte` la contient,
  et il n'y a rien à vérifier. Avec une simple adresse, Ova la demande *sans rien envoyer*,
  la montre, et attend une réponse : aucun mot de passe ne part avant. Une empreinte qui
  change est refusée, jamais « acceptée quand même ».
- **Revenir ne coûte aucun aller-retour** (0-RTT) : bonjour, reprise de session et demande
  d'état partent avec le premier paquet. Le danger connu du 0-RTT est qu'on rejoue ce
  premier paquet ; ici chaque session TLS ne sert **qu'une fois**, et le serveur l'oublie en
  la reprenant. C'est pour cela qu'il n'y a pas de tickets sans mémoire.
- **Un serveur relancé est reconnu tout de suite** : la clé dont dépend la fin des
  connexions vient de sa clé permanente, si bien qu'il peut dire « je ne vous connais
  plus » au premier paquet reçu. Sans cela, chacun attendait douze secondes.
- **Les connexions ont des numéros tirés sur 64 bits.** Ceux que `quinn` donne d'habitude
  n'en ont que 24 au hasard, et il cherche le numéro provisoire d'un nouveau venu parmi ceux
  de tout le monde : à deux mille personnes, l'une d'elles prenait celui d'une autre presque
  à chaque fois, et attendait dix secondes pour rien.
- **La base ne garde que l'empreinte des sessions**, jamais ce qui permet d'en ouvrir une.

## ADR-0042 — Appels : la voix d'abord, une reprise, et les lents n'arrêtent personne

**Contexte.** Une image compressée fait des centaines de paquets. Donnés d'un coup au
réseau, ils font la queue, et la voix derrière eux. Et il suffit d'un paquet perdu pour
abîmer toutes les images suivantes.

**Décision.**

- **La vidéo attend dans notre file, pas dans celle du réseau** : quelques paquets à la
  fois. Une voix n'en a jamais plus que ceux-là devant elle.
- **Un paquet de vidéo manquant est redemandé une fois**, au serveur, qui garde les derniers
  de chaque film : celui qui filme ne le sait même pas. Avec 8 % de pertes, plus de 440
  images sur 450 sont vues. La voix n'est jamais redemandée : elle arriverait trop tard, et
  Opus comble.
- **Pour qui le réseau ne suit pas**, le film s'arrête jusqu'à la prochaine image qui ne
  dépend d'aucune autre. Il voit moins d'images, sans retard ; les autres ne remarquent rien.
- **Un seul demandeur suffit** : une image complète est demandée au plus toutes les 0,8 s à
  celui qui filme, quel que soit le nombre de spectateurs.

## ADR-0043 — Serveur : une base qui évolue, des règles en mémoire, des limites

- **La base se met à jour seule.** Chaque changement est une étape numérotée, dans sa propre
  transaction ; une copie est faite avant. Une base plus récente que le programme est
  refusée : revenir en arrière demande de reprendre la copie.
- **Les permissions sont calculées en un seul endroit** (`access.rs`), par une fonction qui
  ne lit rien ailleurs, et gardées en mémoire tant que rien ne change. Relayer un paquet de
  voix ne consulte jamais la base.
- **Ce qui protège des abus est en mémoire, et borné** : des seaux à jetons pour ce qui est
  permis mais pas trop vite, des délais qui s'allongent après les échecs, un nombre limité
  de connexions par réseau, une preuve d'adresse quand il y a foule, et quatre calculs de
  mot de passe à la fois. Tout oublier au redémarrage est sans conséquence.
- **Personne ne peut noyer les autres.** Ce qui leur est relayé aussitôt (« écrit… », micro
  coupé, noms, gestion d'un serveur) et ce qui demande de la lecture au serveur suit un
  rythme qu'on n'atteint pas à la main. Au-delà, la demande attend son tour au lieu d'être
  refusée : rien ne se perd, et seul celui qui exagère ralentit. Sonner chez quelqu'un est
  limité à part.
- **La prise du serveur est vidée par un fil d'exécution qui ne fait que cela**, dans une
  file d'au plus 16 Mo (`socket.rs`). Linux ne garde que 208 Ko, et quinn ne lit qu'entre
  deux accueils, qui demandent chacun du calcul. Quand mille personnes revenaient ensemble
  après un redémarrage, trois mille paquets se perdaient, et le retour prenait sept à dix
  secondes ; il en prend 0,6. Ceux qui étaient déjà en appel n'y perdent plus rien non plus.
- **Les e-mails** passent par `lettre`, avec le même TLS que le reste et les certificats du
  système. Sans fournisseur, le serveur marche : les codes vont dans son journal, où la
  personne qui le tient peut les lire.
- **Une seule connexion à la base**, avec ses requêtes préparées gardées. Le brief imaginait
  un groupe de connexions, un cache et des écritures groupées ; SQLite n'écrit de toute
  façon qu'une chose à la fois, et ce qui sert tout le temps (permissions, présents, appels)
  n'y est pas lu. À cinq cents personnes, ce n'est pas elle qui limite, mais l'envoi des
  messages à chacun. Un réglage compte plus que tout le reste : sans lui, SQLite prépare de
  nouveau certaines requêtes dès que la valeur cherchée change, et deux mille conversations
  ouvertes dans la même seconde faisaient attendre jusqu'à 0,8 s, contre 4 ms.

## ADR-0044 — Terminal : on demande avant de supposer

**Complète l'ADR-0004 et l'ADR-0005.**

- **Le terminal est interrogé** sur ce qu'il sait faire, et sa réponse l'emporte. Les
  variables d'environnement passent à travers `ssh` et `tmux`, où les images ne passent pas
  toujours : elles ne servent que si rien ne répond.
- **Une case montre un caractère tel qu'on le perçoit**, d'une ou deux cases de large : les
  accents composés, les drapeaux et les familles d'emojis ne se coupent plus. Les tables
  viennent d'`unicode-segmentation` et d'`unicode-width`. Les terminaux ne sont pas d'accord
  sur la largeur de certains emojis : après chacun, le curseur est replacé.
- **Aucun texte ne commande le terminal.** Les caractères de contrôle et ceux qui inversent
  le sens de lecture sont retirés à l'affichage, quoi qu'envoie le serveur ; il les refuse
  aussi de son côté.
- **L'écriture ne bloque pas.** Un terminal lent reçoit moins d'images, jamais du retard.

## ADR-0045 — Interface : un cœur sans terminal, et ce que le client loue

- **`App` ne connaît pas le terminal.** Elle reçoit des touches et des nouvelles, et dessine
  dans une grille. Les tests jouent donc de vraies personnes, au clavier, avec un vrai
  serveur dans le même programme, et lisent l'écran.
- **Tout ce qu'on peut faire est une commande nommée**, qu'on trouve avec `Ctrl+K`, dans les
  menus et parfois sur une touche. Une touche n'est jamais le seul chemin ; la souris n'en
  est pas un.
- **Louées**, parce qu'elles règlent des problèmes sans rapport avec Ova : `image` (images
  fixes, décodage seulement), `toml_edit` (les réglages changés dans Ova laissent les
  commentaires en place), `dirs`, `jiff` (l'heure locale), `qrcode` (double
  authentification). La recherche approchée, l'éditeur, les formulaires et la mise en forme
  des messages sont écrits ici.
- **Les bibliothèques sont optimisées même en développement** : sinon, mots de passe et
  codecs sont dix à cinquante fois plus lents, et les tests avec eux.
- **`image` plutôt que `zune-image`**, que nomme le brief : elle lit les images animées (GIF,
  WebP), et borne la mémoire qu'un fichier peut demander. Ses JPEG passent d'ailleurs par
  `zune-jpeg`.
- **Tout est redessiné à chaque touche, donc rien ne doit dépendre du nombre de gens.** Les
  membres se retrouvent par leur numéro, et leur ordre est gardé tant que personne n'arrive,
  ne part ni ne change de nom ou de rôle. Avant cela, chaque touche prenait 32 ms dans un
  serveur de 3000 membres ; il en faut maintenant 0,2. Un essai à mille membres l'impose
  (`tests/quick.rs`).
- **`Entrée` choisit ce qui est affiché** dans une liste, même si un message vient de la
  changer sans avoir encore été montré.
- **Aucune touche n'attend le disque.** Ce que le client retient d'une fois sur l'autre
  s'écrit à côté, et seule la dernière version compte ; on ne l'attend qu'en quittant. Le
  serveur fait de même pour les fichiers joints, afin que les voix n'attendent pas non plus.

## ADR-0046 — Donner n'importe quoi à Ova

**Contexte.** Tout ce que lit Ova vient de quelqu'un d'autre : terminal, réseau, fichiers,
serveur, invités. Le brief demande du fuzzing pour la saisie et le protocole.

**Décision.** Neuf programmes (`fuzz/`), avec `cargo-fuzz` et libFuzzer, qui mesurent ce
qu'un essai fait parcourir au code pour choisir le suivant. Les deux demandés, et sept
autres : textes des messages, voix et films reçus, sons et vidéos à lire, images, liste des
versions, un serveur malveillant face au client entier, et trois personnes malveillantes
face au serveur entier.

- **Ils cherchent plus que des paniques** : une saisie coupée autrement doit donner la même
  chose, un message compris doit se réécrire pareil, rien ne doit dépasser la largeur, et
  toute demande doit recevoir une réponse et une seule, jamais « erreur interne ».
- **OpenH264 est surveillé lui aussi** (AddressSanitizer), car c'est le seul décodeur qui ne
  soit pas en Rust.
- **Une bibliothèque a le droit de paniquer** en lisant un son, une vidéo ou une image : le
  programme s'en remet (ADR-0038). Pas nous.
- **À part du reste** : autre espace de travail, compilateur « nightly » dans un conteneur
  daté. Rien de cela n'entre dans Ova ni n'est demandé pour le construire.

**Ce qu'ils ont trouvé.** La fin d'une ligne de code invisible si elle suit l'ouverture du
bloc ; un film fabriqué qui fait paniquer la bibliothèque lisant les MP4, sans dommage pour
Ova (gardé parmi les essais). Et, en préparant celui des images, un GIF de 17 Ko qui
occupait un cœur deux minutes et demie chez tous ceux qui l'auraient reçu : le travail
total est maintenant borné.

## ADR-0047 — La cryptographie : AWS-LC, et des échanges de clés qui tiendront

**Qui a décidé.** Le brief nomme `ring`, et ne laisse aucune liberté sur la cryptographie. Le
choix a donc été présenté à la personne qui tient le projet, qui a demandé, le 24 décembre
2026, de prendre le meilleur.

**Contexte.** Le TLS est celui de rustls, qui prend ses calculs ailleurs. L'ADR-0019 avait
choisi `ring`, qui se construit sans rien demander. Trois raisons d'en changer :

- **Ce qui est enregistré aujourd'hui pourra être lu demain** par un ordinateur quantique, si
  les clés ont été échangées comme avant. `ring` ne sait rien faire d'autre ; c'est pourquoi
  rustls en déconseille maintenant l'usage.
- En décembre 2026, Mozilla a pris au sérieux l'annonce d'un progrès contre l'un au moins des
  systèmes à clé publique courants, et rustls préfère depuis la courbe P-384 aux autres.
- **Chez `ring`, P-384 est lent** : le serveur passait deux à quatre millisecondes sur chaque
  arrivée, dans la tâche même qui reçoit les paquets de tout le monde. AWS-LC en demande la
  moitié, calcul post-quantique compris. Cinq cents personnes qui reviennent ensemble après
  un redémarrage sont là en une à trois secondes.

**Décision.**

- **`aws-lc-rs`**, que rustls recommande, partout : connexions, certificats, empreintes,
  mises à jour, e-mails. `ring` n'est plus dans les programmes.
- **Aucun réglage n'est de nous**, ni les courbes, ni les chiffrements, ni leur ordre. Remettre
  une courbe plus rapide en tête aurait suffi à aller vite, et c'était précisément ce qu'il
  ne fallait pas décider ici.
- **Entre deux Ova, les clés sont échangées par X25519 et ML-KEM-768 à la fois**
  (`X25519MLKEM768`) : il faudrait défaire les deux. Un test refuse tout autre choix.
- **Un nouveau serveur reçoit une clé P-384.** Un serveur qui existe garde la sienne, donc
  son empreinte : la changer demanderait à chacun de la vérifier de nouveau.

**Ce que cela ne fait pas.** Le serveur prouve toujours qui il est par une signature
ordinaire, et les mises à jour sont signées par Ed25519 (`minisign`) : on ne peut pas
tricher après coup sur une signature, il faudrait savoir la défaire le jour même. Il faudra y
revenir quand des outils éprouvés signeront autrement.

**Ce que cela coûte.** Un compilateur C, qu'il fallait déjà pour SQLite et OpenH264, et une
construction un peu plus longue.

## ADR-0048 — On écrit aussi dans un salon vocal

**Contexte.** Le plan ne parlait, pour un salon vocal, que de voix, de caméra et d'écran. Le
serveur y refusait donc les messages, alors que le client proposait d'en écrire.

**Décision.** Un salon vocal reçoit des messages comme un salon écrit : mêmes droits, mêmes
non-lus, même historique. C'est là qu'on colle un lien, ou qu'écrit celui qui n'a pas de
micro. Qui peut l'interdire à un rôle le fait comme ailleurs, avec les droits du salon.

## ADR-0049 — Le dernier état entendu est le bon, même quand tout change à la fois

**Contexte.** Un message envoyé pendant qu'une page d'historique était en route pouvait
ne jamais s'afficher ; un appel ou une présence pouvait rester sur un état dépassé.

**Décision.**
- Le client garde ce qu'il entend tant qu'une partie de l'état est attendue, et le rejoue
  par-dessus à son arrivée (`Model::expect`).
- Le serveur annonce qui est là, qui est dans un appel, qui entre ou sort et ce que devient
  une conversation l'un après l'autre, tel que c'est à cet instant. Chaque conversation et
  chaque serveur a son tour, qui n'attend pas celui des autres (`service/turns.rs`).
- Un compte de messages non lus dit jusqu'à quel message il a été fait
  (`ReadState::counted_to`) ; le client y ajoute ce qu'il a entendu ensuite. Une mention
  qui apparaît ou disparaît est signalée à ceux qu'elle concerne, s'ils sont dans la
  conversation.
- La description d'un serveur dit ce qui reste à lire dans chacun de ses salons : un salon
  qui s'ouvre à quelqu'un arrive avec ce qui s'y est dit.

**Conséquence.** Le protocole change avant toute publication : client et serveur d'avant et
d'après cette décision ne vont pas ensemble. L'essai `tests/ui/storm.rs` fait arriver des
appareils en pleine tempête et vérifie qu'ils finissent tous par savoir la même chose.

## ADR-0050 — Un numéro ne sert qu'une fois, et chacun a sa liste de conversations

**Contexte.** SQLite redonne le numéro de la dernière ligne supprimée. Un salon créé juste
après la suppression d'un autre pouvait donc porter le même numéro : un appareil qui avait
manqué la suppression prenait le nouveau pour l'ancien, avec ses messages et ses non-lus.
Seuls les messages y échappaient.

**Décision.** Comptes, sessions, conversations, serveurs, salons et rôles reçoivent des
numéros qui ne reviennent jamais (`AUTOINCREMENT`). La base passe pour cela en version 3 :
les tables concernées sont refaites à l'identique, après la copie de sauvegarde qui précède
toute mise à niveau.

La même version note, personne par personne, si une conversation à deux est dans sa liste :
elle y entre quand on l'ouvre, ou quand l'autre y écrit ou appelle, et n'en sort plus. Avant,
seul le premier à l'ouvrir la gardait tant qu'elle était vide, et appeler quelqu'un à qui
l'on n'avait jamais écrit ne lui montrait rien.

## ADR-0051 — Rien en bas de l'écran, et une croix de touches pour s'y déplacer

**Contexte.** Le brief demandait une ligne d'état permanente. Elle disait l'état du terminal,
les touches de base et le nom du serveur : utile le premier jour, de trop ensuite. Et passer
d'une zone à l'autre demandait d'appuyer plusieurs fois sur `Tab`.

**Décision**, demandée par le propriétaire du projet.
- La dernière ligne est rendue à la conversation. Les touches et ce que sait faire le terminal
  sont dans l'aide (`F1`).
- `Ctrl` avec Z, Q, S, D mène droit aux messages, aux conversations, à ce qu'on écrit, aux
  membres : une croix sur un clavier français, disposée comme l'écran. `Ctrl+A` quitte.
  `Alt+Z` annule en écrivant, à la place de `Ctrl+Z`.

**Ce qui reste toujours en vue.** Que le serveur ne répond pas, et, pendant un appel, ce que
les autres entendent et voient : micro, caméra, écran. C'est dit dans le titre de la
conversation, ou sur la première ligne s'il n'y a pas de titre, et jamais recouvert. Pendant
une coupure aussi, puisque l'appel reprend tout seul. Les essais le vérifient sur chaque écran
qu'ils dessinent, et l'un d'eux appuie sur des touches au hasard. Quand il n'y a rien de tel
à dire, il n'y a rien.

**Et la place.** Entre la liste des conversations et celle des membres, la conversation garde
au moins 40 colonnes : dans une fenêtre trop étroite pour les trois, celle des membres prend la
place de l'autre tant que le clavier y est.

**Quitter par accident.** Ailleurs, `Ctrl+A` choisit souvent tout un texte. Ova demande donc
avant de quitter s'il y a quelque chose à perdre : un appel, un message ou un formulaire
commencé.

## ADR-0052 — Une nouvelle version se propose dès le lancement

**Contexte.** Ova cherchait une nouvelle version une fois par jour au plus, et le disait par un
mot de quelques secondes dans un coin (ADR-0039). Une version parue depuis dix minutes pouvait
donc n'être annoncée que le lendemain, et passer inaperçue.

**Décision**, demandée par le propriétaire du projet : Ova regarde **à chaque lancement**, et
pose la question aussitôt. S'il reste ouvert, il regarde encore une fois par jour. Sans réseau
au lancement, il réessaie une minute après, puis de moins en moins souvent. Rien ne s'installe
sans un oui, et `updates = false` arrête tout cela.

**Une question que personne n'attendait ne gêne personne.** Elle ne se pose que si l'on ne fait
rien d'autre à ce moment-là. Toute touche qui n'y répond pas la ferme et fait ce qu'elle aurait
fait sans elle : qui commence à écrire ne perd pas une lettre, et n'installe rien en envoyant
son message. Un mot dans un coin dit alors comment faire plus tard. Il en va de même quand la
nouvelle version est prête et qu'il reste à redémarrer.

**On ne propose que ce qui est possible.** Rien si la version n'existe pas pour cet
ordinateur ; et si seul un administrateur peut remplacer le programme, la commande à taper
plutôt qu'une question.

**Ce qui sort de l'ordinateur** reste le même, plus souvent : deux petits fichiers demandés en
HTTPS, par « ova », sans rien dire d'autre.
