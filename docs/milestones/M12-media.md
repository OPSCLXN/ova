# M12 — Son et image réels

Les appels portent la voix, la caméra et l'écran ; les vidéos et les sons des messages
se lisent dans Ova. Tout se commande au clavier. Les choix sont expliqués dans
[DECISIONS.md](../DECISIONS.md), ADR-0034 à ADR-0038.

## Ce qui est là

- **La voix** (`ova_media::voice`) : Opus, tampon de réception qui s'adapte, pertes
  comblées, retard rattrapé sans changer la hauteur de la voix, écho et bruit retirés,
  niveau automatique, rien d'envoyé pendant les silences.
- **Les appareils** (`ova_media::sound`, `sight`) : micros et haut-parleurs par PulseAudio
  ou PipeWire, ALSA sinon, WASAPI sous Windows ; caméras et écrans par ce que chaque
  système offre.
- **La vidéo des appels** (`ova_media::video`) : H.264, une seule reprise de chaque paquet
  perdu, débit qui suit ce que le réseau accepte. Le serveur fait passer la voix avant la
  vidéo, et ne retient que les spectateurs lents.
- **Les fichiers** (`ova_media::play`) : MP4, MOV, MP3, AAC, Opus, Vorbis, FLAC, ALAC, WAV…
  sans rien installer ; le reste avec le programme `ffmpeg` s'il est là. Pause, sauts,
  volume, pochettes. Pendant un appel, le fichier s'entend parmi les voix : l'annulation
  d'écho le connaît.
- **Les images dans le terminal** (`ova_term::graphics`) : kitty, iTerm2, sixel ou
  demi-blocs, au pas de ce que le terminal arrive à montrer.

## Mesuré

Entre deux vrais clients et un vrai serveur, dans un conteneur sans carte son ni réseau,
avec de faux micros, de faux haut-parleurs et un écran qui n'existe qu'en mémoire :

| | |
|---|---|
| De la bouche à l'oreille | 97 ms (objectif : moins de 150) |
| Écho restant | -79 dB |
| Processeur, appel vocal | moins de 10 % d'un cœur |
| Écran de 1920 × 1080 partagé : retard de l'image | 0,1 s |
| Vidéo d'un message, entre l'éclair vu et le bip entendu | 2 ms dans Konsole, 5 à 7 dans kitty, 12 dans xterm, 29 dans foot (médianes) |
| Processeur, vidéo de 640 × 360 à 30 images/s | 30 % (kitty) à 65 % (xterm) d'un cœur |
| Processeur et mémoire, vidéo de 1920 × 1080 dans xterm | 82 % d'un cœur, 103 Mo |

Avec 8 % de paquets perdus, plus de 440 images vues sur 450.

## Essayer sans toucher aux appareils de l'ordinateur

Les essais ordinaires (`cargo test`) n'ouvrent ni micro, ni caméra, ni écran. Ceux qui en
demandent sont ignorés par défaut, et se lancent dans des conteneurs :

    essais/essais.sh images     # une fois
    essais/essais.sh tout       # ou : son, x11, wayland, gnome, camera

Voir [essais/LISEZMOI.md](../../essais/LISEZMOI.md).

## Pas vérifié

Un vrai Windows (les essais ont tourné sous Wine), une vraie caméra, un vrai micro, KDE et
Hyprland, iTerm2 lui-même, le repli ALSA et WASAPI avec du vrai matériel.
