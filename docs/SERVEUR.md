# Tenir un serveur Ova

Un serveur Ova tient sur un petit ordinateur : un seul programme, `ova-server`, sans base
de données à installer. Il garde les comptes, les messages et les fichiers, et relaie les
appels.

Il lui faut **un port ouvert en UDP**, 24454 par défaut : sur l'ordinateur s'il a un
pare-feu, et sur votre box, où ce port doit être redirigé vers lui. C'est bien de l'UDP :
rediriger le TCP ne suffit pas.

## L'installer

### Avec systemd (Debian, Ubuntu, Fedora…)

    curl -fLO https://github.com/OPSCLXN/ova/releases/latest/download/installer-serveur.sh
    less installer-serveur.sh        # ce qu'il fait est écrit en tête
    sudo sh installer-serveur.sh

Avec un programme que vous avez construit vous-même (`dist/paquets.sh`) :

    sudo sh dist/installer-serveur.sh target/paquets/ova-server-linux-x86_64

Le serveur démarre aussitôt, puis avec l'ordinateur. Il tourne sous un utilisateur à lui,
qui n'a accès qu'à son dossier et au réseau.

Plus bas, les commandes `sudo ova-server …` lisent les réglages de ce service. Si votre
système répond « command not found », écrivez `sudo /usr/local/bin/ova-server …`.

| | |
|---|---|
| Réglages | `/etc/ova-server.env`, puis `sudo systemctl restart ova-server` |
| Données | `/var/lib/ova-server` |
| Journal | `journalctl -u ova-server` |
| Le retirer | `sudo sh installer-serveur.sh --retirer` (les données restent) |

### Avec Docker

    dist/paquets.sh statique
    docker build -t ova-server -f dist/serveur.Dockerfile target/paquets
    cp -r dist/docker ~/ova-serveur && cd ~/ova-serveur
    nano reglages.env                # au moins OVA_PUBLIC_HOST
    docker compose up -d
    docker exec ova ova-server lien

Le conteneur n'a aucun droit sur la machine, et redémarre avec elle. Les autres commandes de
cette page s'écrivent `docker exec ova ova-server …`, et le journal se lit avec
`docker logs ova`.

Il se sert du réseau de la machine : le serveur voit ainsi la vraie adresse de chacun, dont
il a besoin pour limiter les abus. Avec une redirection de port de Docker, tout le monde
peut sembler venir de la même, et `OVA_MAX_PER_NETWORK` doit alors être augmenté.

Après un changement dans `reglages.env`, ou une nouvelle image, `docker compose up -d`
suffit : les données sont dans un volume, `ova-donnees`.

### À la main, ou sous Windows

    OVA_STATE_DIR=/chemin/des/donnees ./ova-server

Sous Windows, `ova-server.exe` se lance de la même façon ; les réglages sont des variables
d'environnement.

## Le faire connaître

    sudo ova-server lien

donne une adresse `ova://…` : c'est elle qu'il faut envoyer à vos amis, qui la collent dans
Ova ou lancent `ova "ova://…"`. Elle contient l'empreinte du serveur : personne ne pourra
se faire passer pour lui. Définissez `OVA_PUBLIC_HOST` pour que la bonne adresse y figure.

Sans le lien, on peut aussi donner l'adresse seule. Ova montre alors l'empreinte à la
première visite, à comparer avec celle que vous donnez.

La première personne inscrite n'a pas de droits particuliers : chacun crée ses propres
serveurs (au sens de Discord) dans Ova, et en est propriétaire. Quand tout le monde a son
compte, `OVA_OPEN_REGISTRATION=non` ferme les inscriptions.

## Les e-mails

Ils servent à vérifier les adresses et à rendre un mot de passe oublié. Il vous faut un
compte d'envoi (SMTP) chez votre hébergeur ou votre messagerie :

    OVA_SMTP_HOST=smtp.exemple.fr
    OVA_SMTP_USER=ova@exemple.fr
    OVA_SMTP_PASSWORD=le mot de passe
    OVA_MAIL_FROM=Ova <ova@exemple.fr>

    sudo ova-server test-mail vous@exemple.fr

La connexion est chiffrée d'emblée (port 465) ; `OVA_SMTP_PORT=587` passe par STARTTLS.
Certaines messageries veulent un « mot de passe d'application ».

**Sans e-mails, tout marche aussi.** Les adresses ne sont alors pas vérifiées, et pour un
mot de passe oublié, c'est vous qui donnez un code :

    sudo ova-server code son-adresse@exemple.fr

## Sauvegarder

    sudo ova-server sauvegarde /chemin/copie.db

copie la base sans arrêter le serveur. Il faut aussi garder le reste de
`/var/lib/ova-server` : les fichiers joints (`blobs`) et surtout les clés (`master.key`,
`key.der`, `cert.der`). Sans elles, une base restaurée ne suffit pas : la double
authentification ne marcherait plus, et vos amis verraient un serveur inconnu.

Pour restaurer : arrêter le serveur, remettre le dossier en place avec la copie sous le nom
`ova.db`, vérifier qu'il appartient à `ova-server`, redémarrer.

## Mettre à jour

    sudo ova-server maj && sudo systemctl restart ova-server

La nouvelle version est refusée si elle n'est pas signée par la clé des auteurs d'Ova, si
elle est plus ancienne, ou si elle ne démarre pas sur cet ordinateur. Les clients se
reconnectent seuls ; les appels en cours reprennent.

## Les réglages

`ova-server help` les montre tous, avec leur valeur par défaut. Une valeur qui n'a pas de
sens empêche le serveur de démarrer, avec l'explication dans le journal, plutôt que d'être
ignorée.

| Réglage | Rôle | Par défaut |
|---|---|---|
| `OVA_ADDR` | adresse et port d'écoute | `0.0.0.0:24454` |
| `OVA_PUBLIC_HOST` | nom ou adresse à mettre dans le lien | |
| `OVA_NAME` | nom du serveur, montré à tous | `Ova` |
| `OVA_STATE_DIR` | dossier des données | `./ova-state` |
| `OVA_DB` | base de données | `ova.db` dans ce dossier |
| `OVA_OPEN_REGISTRATION` | accepter de nouveaux comptes | `oui` |
| `OVA_REQUIRE_EMAIL` | vérifier les adresses | `oui` avec des e-mails |
| `OVA_MAX_ATTACH_MB` | taille maximale d'un fichier | `100` |
| `OVA_STORAGE_LIMIT_MB` | place pour tous les fichiers | `20480` |
| `OVA_MAX_STREAM_KBPS` | débit d'un participant à un appel | `6000` |
| `OVA_MAX_CONNECTIONS` | connexions en même temps | `4096` |
| `OVA_MAX_PER_NETWORK` | depuis une même adresse | `64` |
| `OVA_SMTP_HOST`, `_PORT`, `_SECURITY`, `_USER`, `_PASSWORD`, `_PASSWORD_FILE` | envoi d'e-mails | |
| `OVA_MAIL_FROM` | expéditeur | l'identifiant |
| `OVA_UPDATE_URL` | où chercher les nouvelles versions | les publications GitHub |

### Un port sous 1024, ou les données ailleurs

Le service n'a que les droits dont il a besoin d'habitude. Le port 443, par exemple, passe
là où les autres sont bloqués, et demande un droit de plus. `sudo systemctl edit ova-server`,
puis :

    [Service]
    PrivateUsers=no
    CapabilityBoundingSet=CAP_NET_BIND_SERVICE
    AmbientCapabilities=CAP_NET_BIND_SERVICE

Pour garder les données sur un autre disque, copier le dossier (`sudo cp -a`), définir
`OVA_STATE_DIR`, et ajouter ce dossier dans le même fichier :

    [Service]
    ReadWritePaths=/mnt/disque/ova

## Quand quelque chose ne va pas

- **Personne ne peut se connecter** : le port est-il redirigé **en UDP** ? Depuis le même
  réseau, l'adresse publique ne marche pas toujours : essayez l'adresse locale.
- **« Ce n'est pas le serveur attendu »** : les clés du serveur ont changé, par exemple
  après une réinstallation sans restaurer son dossier. Redonnez le lien.
- **« Un autre ova-server utilise déjà… »** : il tourne déjà avec ce dossier.
- Pour en savoir plus : `RUST_LOG=debug` dans les réglages.
