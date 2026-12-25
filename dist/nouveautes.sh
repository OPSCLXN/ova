#!/bin/bash
# Ce que docs/NOUVEAUTES.md dit d'une version : dist/nouveautes.sh 1.2.3
# Chaque paragraphe sur une seule ligne : GitHub montrerait les retours à la ligne.
set -euo pipefail
cd "$(dirname "$0")/.."
version=${1:?"version, par exemple 1.2.3"}
texte=$(awk -v v="$version" '
  function pose() { if (phrase != "") print phrase; phrase = "" }
  /^## / { pose(); dedans = ($2 == v); next }
  !dedans { next }
  /^[[:space:]]*$/ { pose(); print ""; next }
  /^- / { pose(); phrase = $0; next }
  { sub(/^[[:space:]]+/, ""); phrase = phrase (phrase == "" ? "" : " ") $0 }
  END { pose() }
' docs/NOUVEAUTES.md)
[ -n "${texte//[[:space:]]/}" ] || { echo "docs/NOUVEAUTES.md ne dit rien de la version $version" >&2; exit 1; }
printf '%s\n' "${texte#$'\n'}"
