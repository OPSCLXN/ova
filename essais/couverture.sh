#!/usr/bin/env bash
# Mesure la part du code que les essais automatiques parcourent.
#
#   essais/couverture.sh              par crate, puis les fichiers les moins parcourus
#   essais/couverture.sh <fichier>…   les lignes que rien n'a exécutées dans ces fichiers
#                                     (la fin de leur nom suffit), d'après la dernière mesure
#
# Demande les outils de LLVM : rustup component add llvm-tools
set -euo pipefail

# Cargo passe par ici pour compiler nos crates, et elles seules.
if [ "${OVA_COUVERTURE:-}" = 1 ]; then exec "$@" -Cinstrument-coverage; fi

moi=$(realpath "$0")
cd "$(dirname "$moi")/.."
dossier=$PWD/target/couverture
if [ $# -gt 0 ]; then
  [ -f "$dossier/oubliees.txt" ] || { echo "Rien n'est mesuré : essais/couverture.sh" >&2; exit 1; }
  for fichier in "$@"; do
    awk -v fin="${fichier#./}:" '/^\//{oui = substr($0, length($0) - length(fin) + 1) == fin} oui' "$dossier/oubliees.txt"
  done
  exit
fi

outils=$(rustc --print sysroot)/lib/rustlib/$(rustc -vV | sed -n 's/^host: //p')/bin
PATH=$outils:$PATH
command -v llvm-cov llvm-profdata > /dev/null || {
  echo "Il manque les outils de LLVM : rustup component add llvm-tools" >&2; exit 1; }

# llvm-cov <ce qu'on lui demande> [options et fichiers…] : avec la mesure et tous les
# programmes d'essai, dont il veut le premier à part
cov() {
  local quoi=$1 premier autres; shift
  { read -r premier; mapfile -t autres; } < "$dossier/programmes.txt"
  llvm-cov "$quoi" --instr-profile="$dossier/mesure.profdata" "$premier" "${autres[@]/#/--object=}" "$@"
}

export CARGO_TARGET_DIR=$dossier CARGO_INCREMENTAL=0 CARGO_PROFILE_DEV_DEBUG=0
export CARGO_TERM_COLOR=never # on lit plus bas ce que Cargo écrit
export RUSTC_WORKSPACE_WRAPPER=$moi OVA_COUVERTURE=1
mkdir -p "$dossier"
profils=$(mktemp -d "$dossier/profils-XXXXXX")
trap 'rm -r "$profils"' EXIT
export LLVM_PROFILE_FILE=$profils/%p-%m.profraw

cargo test --workspace --locked --no-run 2>&1 | tee "$dossier/construction.txt" | grep -E '^(error|warning)' >&2 || true
sed -n 's/^ *Executable .*(\(.*\))$/\1/p' "$dossier/construction.txt" > "$dossier/programmes.txt"
[ -s "$dossier/programmes.txt" ] || { echo "Aucun programme d'essai construit : $dossier/construction.txt" >&2; exit 1; }
cargo test --workspace --locked --no-fail-fast > "$dossier/essais.txt" 2>&1 || {
  grep -E '^test .*FAILED|^error|panicked' "$dossier/essais.txt" >&2; exit 1; }
find "$profils" -name '*.profraw' > "$dossier/profils.txt"
llvm-profdata merge --sparse --input-files="$dossier/profils.txt" -o "$dossier/mesure.profdata"

ailleurs='/\.cargo/|/rustc/|/target/|/tests/|/benches/'
cov report --ignore-filename-regex="$ailleurs" > "$dossier/rapport.txt"
cov show --show-instantiations=false --ignore-filename-regex="$ailleurs" |
  awk -F'|' '/^\//{print; next} $2 ~ /^ *0$/{if ($1+0 != dernier+1) print "    …"; print; dernier=$1+0}' > "$dossier/oubliees.txt"
rm -r "$dossier/debug" "$dossier/mesure.profdata" # plus d'un gigaoctet, dont tout est tiré
awk '
  function part(vues, toutes) { return sprintf("%.1f %%", toutes ? 100 * vues / toutes : 100) }
  $1 ~ /\.rs$/ { split($1, p, "/"); lignes[p[1]] += $8; vides[p[1]] += $9 }
  $1 == "TOTAL" { total = $8; manque = $9 }
  END {
    print "| Crate | Lignes | Parcourues |\n|---|---:|---:|"; fflush()
    for (c in lignes) print "| " c " | " lignes[c] " | " part(lignes[c] - vides[c], lignes[c]) " |" | "sort"
    close("sort")
    print "| **Tout** | " total " | **" part(total - manque, total) "** |"
  }' "$dossier/rapport.txt"
printf '\nLes moins parcourus, au-delà de cinquante lignes :\n\n| Fichier | Lignes | Parcourues |\n|---|---:|---:|\n'
awk '$1 ~ /\.rs$/ && $8 > 50 {printf "%.1f\t| %s | %s | %.1f %% |\n", 100*($8-$9)/$8, $1, $8, 100*($8-$9)/$8}' "$dossier/rapport.txt" |
  sort -n | head -12 | cut -f2-
