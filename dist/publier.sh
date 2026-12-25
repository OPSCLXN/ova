#!/bin/bash
# Signe le brouillon préparé par GitHub pour une étiquette, et le publie après
# confirmation : dist/publier.sh v1.2.3. Demande « gh », connecté à votre compte.
# OVA_CLE : la clé secrète, si elle n'est pas dans ~/.ova-signature/ova.key.
set -euo pipefail
cd "$(dirname "$0")/.."
etiquette=${1:?"étiquette, par exemple v1.2.3"}
cle=${OVA_CLE:-$HOME/.ova-signature/ova.key}
[ -r "$cle" ] || { echo "clé secrète introuvable : $cle" >&2; exit 1; }
command -v gh > /dev/null || { echo "gh n'est pas installé : voir docs/PUBLIER.md pour faire sans" >&2; exit 1; }

mkdir -p target
dossier=$(mktemp -d "target/publication-$etiquette-XXXX")
gh release download "$etiquette" --dir "$dossier"
for attendu in ova-linux-x86_64 ova-linux-x86_64-statique ova-windows-x86_64.exe \
  ova-server-linux-x86_64 ova-server-linux-x86_64-statique ova-server-windows-x86_64.exe installer-serveur.sh; do
  [ -f "$dossier/$attendu" ] || { echo "il manque $attendu dans le brouillon" >&2; exit 1; }
done
chmod +x "$dossier/ova-linux-x86_64"
[ "$("$dossier/ova-linux-x86_64" version)" = "ova ${etiquette#v}" ] || { echo "le programme n'est pas de cette version" >&2; exit 1; }
cargo run -q --release -p ova-net --example signer -- "$cle" "$dossier" "${etiquette#v}"
gh release upload "$etiquette" --clobber "$dossier/SHA256SUMS" "$dossier/SHA256SUMS.minisig"
gh release edit "$etiquette" --title "Ova ${etiquette#v}"

read -r -p "Rendre Ova ${etiquette#v} publique maintenant ? [oui/non] " reponse
if [ "$reponse" = oui ]; then
  gh release edit "$etiquette" --draft=false --latest
  echo "C'est fait : chaque Ova la proposera à son prochain lancement."
else
  echo "Elle reste en brouillon, signée. Pour la publier : gh release edit $etiquette --draft=false --latest"
fi
