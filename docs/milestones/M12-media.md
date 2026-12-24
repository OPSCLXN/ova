# M12 — Son et image réels (en cours)

## Fait
- `ova_media::voice` : Opus, tampon de réception adaptatif, récupération des
  pertes, rattrapage du retard sans changer la hauteur de la voix, annulation
  d'écho, réduction de bruit, niveau automatique, rien d'envoyé dans les silences.
- `ova_media::sound` : micros et haut-parleurs, PulseAudio/PipeWire, repli ALSA,
  Windows (WASAPI). **Inachevé, voir ci-dessous.**

## Défaut connu, à corriger en premier
Avec PulseAudio, un flux s'arrête souvent de lui-même après 0 à 0,3 s : l'essai
réel échoue environ trois fois sur quatre. Démarrer le flux en pause puis le
lancer n'y change rien (essayé). À chercher du côté de la boucle de la
bibliothèque `pulseaudio` 0.3.2, ou à remplacer par notre propre client du
protocole. ALSA et Windows n'ont jamais été essayés (Windows : compile).

L'essai demande un serveur de son dans un conteneur, avec un faux haut-parleur
`nul`, jamais les appareils de l'ordinateur :

    PULSE_SERVER=unix:/chemin/native cargo test -p ova-media --test sound -- --ignored

## Reste à faire
Brancher la voix aux appels du client (`app/call.rs`), vue d'appel (F4), réglages
des appareils, H.264, caméra, écran, lecture des vidéos et des sons.
