# M12 — Son et image réels (en cours)

## Fait
- `ova_media::voice` : Opus, tampon de réception adaptatif, récupération des
  pertes, rattrapage du retard sans changer la hauteur de la voix, annulation
  d'écho, réduction de bruit, niveau automatique, rien d'envoyé dans les silences.
- `ova_media::sound` : micros et haut-parleurs, PulseAudio/PipeWire, repli ALSA,
  Windows (WASAPI).

## Essayer le son sans toucher aux appareils de l'ordinateur
L'essai réel demande un serveur de son dans un conteneur, avec un faux
haut-parleur appelé `nul` :

    PULSE_SERVER=unix:/chemin/native cargo test -p ova-media --test sound -- --ignored

Il passe avec PulseAudio 16.1 et PipeWire 1.4.2 : ce qui est joué est entendu 26 à
32 ms plus tard. Avec PulseAudio 16.1, le faux haut-parleur doit être chargé avec
`norewinds=1` : sans cela il se fige de lui-même, y compris avec `pacat`.

## Reste à faire
Brancher la voix aux appels du client (`app/call.rs`), vue d'appel (F4), réglages
des appareils, H.264, caméra, écran, lecture des vidéos et des sons.
