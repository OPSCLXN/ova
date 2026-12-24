# Donner n'importe quoi à Ova

Ces programmes envoient à chaque partie d'Ova des millions de données absurdes, choisies
pour aller partout dans son code (`cargo-fuzz`, libFuzzer). La moindre panique, lecture hors
de la mémoire ou réponse contraire à nos règles les arrête, et l'exemple qui l'a provoquée
est gardé.

Une seule chose est pardonnée : la panique d'une bibliothèque qui lit un son, une vidéo ou
une image. Le programme s'en remet (`ova_core::panics`), et dit que le fichier est abîmé.

    fuzz/fuzz.sh                  tout, une minute chacun
    fuzz/fuzz.sh 600              tout, dix minutes chacun
    fuzz/fuzz.sh 600 client       celui-là seulement

Il faut Docker : le compilateur dont ils ont besoin est dans un conteneur. Les résultats
sont dans `target/fuzz`, dont les exemples trouvés (`artifacts`).

| | ce qui reçoit | ce qui est vérifié en plus |
|---|---|---|
| `saisie` | ce que le terminal envoie | la façon dont c'est coupé ne change rien |
| `protocole` | trames et messages | ce qui est compris se réécrit pareil |
| `texte` | mise en forme des messages, saisie | rien ne dépasse la largeur |
| `appel` | voix et films des autres, OpenH264 compris | aucun son absurde |
| `fichier` | vidéos et sons, comme pour les lire | |
| `image` | images, comme dans une conversation | la taille annoncée est la vraie |
| `versions` | liste signée des nouvelles versions | rien n'est accepté sans signature |
| `client` | un serveur qui dit n'importe quoi, et des touches au hasard | tout se dessine |
| `serveur` | trois personnes qui demandent n'importe quoi | une réponse chacune, jamais « erreur interne » |

`semences.rs` écrit les exemples corrects dont ils partent.
