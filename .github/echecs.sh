#!/bin/bash
# Dit en tête du résultat, chez GitHub, quels essais ont échoué et pourquoi : pas besoin de
# le chercher dans le journal. .github/echecs.sh <sortie de cargo test>
[ -f "$1" ] || exit 0
awk '
  function dire() { if (nom) print "::error title=" nom "::" texte; nom = "" }
  { sub(/\r$/, ""); gsub(/%/, "%25") }
  /^---- .* stdout ----$/ { dire(); nom = $2; gsub(/:/, "%3A", nom); texte = ""; next }
  /^failures:$/ { dire() }
  nom && length(texte) < 3000 { texte = texte $0 "%0A" }
  END { dire() }' "$1"
