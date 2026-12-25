# Publier une version d'Ova

Ce que les gens installent est construit par GitHub, puis **signé sur votre ordinateur**.
La clé qui signe n'est ni dans le dépôt, ni chez GitHub : même quelqu'un qui aurait votre
compte GitHub ne pourrait pas faire installer un programme à lui par `ova maj`.

## La clé

La clé publique est dans `dist/ova.pub`, et dans chaque programme construit. La clé secrète
est un petit fichier que vous seul gardez ; ici, `~/.ova-signature/ova.key`.

- **Gardez-en une copie hors de cet ordinateur** (clé USB rangée, coffre de mots de passe).
  Perdue, plus aucune mise à jour ne sera acceptée : il faudrait que chacun réinstalle Ova.
- Volée, elle permet de signer de fausses versions. Changez-la alors sans attendre.

Pour en changer : `cargo run -p ova-net --example signer -- cle nouvelle.key`, ajouter la
nouvelle clé publique à la liste `KEYS` de `crates/ova-net/src/update.rs` **à côté** de
l'ancienne, et publier cette version signée avec l'ancienne. L'ancienne se retire à la
version suivante, une fois que tout le monde a la nouvelle.

## Une nouvelle version

1. Changer le numéro dans `Cargo.toml` (`[workspace.package]`), lancer `cargo check` ici et
   dans `fuzz` pour que les deux `Cargo.lock` suivent. Écrire ce que la version apporte dans
   [NOUVEAUTES.md](NOUVEAUTES.md) : ce texte sera sur sa page. Enregistrer.
2. Poser l'étiquette et la pousser :

       git tag v1.2.3
       git push origin v1.2.3

   GitHub rejoue tous les tests, construit les programmes et prépare un **brouillon** de
   publication, que personne ne voit.
3. Signer. Avec l'outil `gh` de GitHub :

       dist/publier.sh v1.2.3

   Il prend les fichiers du brouillon, les signe, ajoute les signatures, puis demande
   confirmation avant de rendre la version publique.

   Sans `gh` : télécharger les fichiers du brouillon dans un dossier vide, puis

       cargo run --release -p ova-net --example signer -- ~/.ova-signature/ova.key <dossier> 1.2.3

   ajouter au brouillon les deux fichiers créés, `SHA256SUMS` et `SHA256SUMS.minisig`,
   enlever « à signer » de son titre, et le publier.

Une fois la version publique, chaque Ova la propose à son prochain lancement, ou dans la
journée s'il reste ouvert.

## Ce qui est publié

| Fichier | Pour |
|---|---|
| `ova-linux-x86_64` | Linux courants (Debian 10, Ubuntu 20.04, Fedora, RHEL 8 et suivants) |
| `ova-linux-x86_64-statique` | tous les autres, dont Alpine ; tout marche sauf le partage d'écran sous Wayland |
| `ova-windows-x86_64.exe` | Windows 10 et 11 |
| `ova-server-…` | le serveur, sous les mêmes formes |
| `installer-serveur.sh` | l'installation du serveur ([SERVEUR.md](SERVEUR.md)) |
| `SHA256SUMS`, `SHA256SUMS.minisig` | les sommes de tout cela, et leur signature |

La signature est au format de [minisign](https://jedisct1.github.io/minisign/). Quiconque
veut vérifier un téléchargement à la main :

    minisign -Vm SHA256SUMS -P RWRp2JeccKFT5+bAD/rHbxTf6xDU4BPNELkLNVatzOsq+OMDPE0SF4Xd
    sha256sum -c --ignore-missing SHA256SUMS

## Si le dépôt n'est pas public

Les publications d'un dépôt privé demandent un compte : `ova maj` ne pourrait pas les lire.
Déposez alors les mêmes fichiers dans un dossier de votre site, et construisez les
programmes en disant où :

    OVA_UPDATE_URL=https://exemple.fr/ova dist/paquets.sh

La même variable, donnée à `ova` ou `ova-server` au lancement, l'emporte sur celle de la
construction. Elle peut aussi désigner un dossier, par exemple une clé USB : ce qui compte
est la signature, pas l'endroit.

## Construire sur son ordinateur

    dist/paquets.sh          # tout, dans des conteneurs Docker ; résultat dans target/paquets
    dist/essaie-paquets.sh   # vérifier qu'ils démarrent sur d'autres Linux

La version Windows construite ainsi sert à essayer. Celle qui est publiée est construite par
GitHub avec les outils de Microsoft.

Windows et les navigateurs peuvent se méfier d'un programme sans certificat Microsoft
(« SmartScreen »), même signé comme ici : « Informations complémentaires », puis « Exécuter
quand même ». Un certificat s'achète chaque année ; il n'est pas nécessaire entre amis.
