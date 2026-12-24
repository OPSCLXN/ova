#!/bin/bash
# Lance les programmes de fuzzing, tous en même temps : fuzz.sh [secondes] [cible…]
# Voir LISEZMOI.md.
set -euo pipefail
cd "$(dirname "$0")/.."
secondes=${1:-60}; shift || true
[ $# -gt 0 ] || set -- saisie protocole texte appel fichier image versions client serveur
dehors=$PWD/target/fuzz
depot=${CARGO_HOME:-$HOME/.cargo}/registry
mkdir -p "$dehors"/{construit,corpus,artifacts,journaux} "$depot"
docker build -q -t ova-fuzz fuzz > /dev/null

dedans() { # [options de docker] -- commande
  local options=()
  while [ "$1" != -- ]; do options+=("$1"); shift; done; shift
  docker run --rm --init --cpu-shares 128 --user "$(id -u):$(id -g)" --tmpfs /tmp:size=2g,mode=1777 \
    -v "$PWD:/ova:ro" -v "$PWD/fuzz:/ova/fuzz" -v "$dehors/construit:/cible" -v "$dehors:/dehors" -v "$depot:/cargo/registry" -w /ova \
    -e HOME=/tmp -e CARGO_HOME=/cargo -e CARGO_TARGET_DIR=/cible -e CARGO_TERM_COLOR=never \
    -e CC=clang -e CXX=clang++ \
    -e CFLAGS="-fsanitize=address,fuzzer-no-link -fno-omit-frame-pointer" \
    -e CXXFLAGS="-fsanitize=address,fuzzer-no-link -fno-omit-frame-pointer" \
    "${options[@]}" ova-fuzz "$@"
}

# Les plus lents travaillent à plusieurs sur les mêmes exemples, s'il y a de la place.
combien() {
  if [ "$(nproc)" -ge 12 ]; then
    case $1 in client | serveur) echo 3; return ;; appel | fichier | image) echo 2; return ;; esac
  fi
  echo 1
}

echo "Construction…"
dedans -- cargo fuzz build --target-dir /cible
programmes=/cible/x86_64-unknown-linux-gnu/release
for cible in "$@"; do
  [ -d "$dehors/corpus/$cible" ] && continue
  dedans --network none -- "$programmes/semences" /dehors/corpus
  break
done

echo "Essais : $* ($secondes s chacun)"
for cible in "$@"; do
  mkdir -p "$dehors/corpus/$cible" "$dehors/artifacts/$cible"
  for n in $(seq "$(combien "$cible")"); do
    dedans --network none -- "$programmes/$cible" "/dehors/corpus/$cible" \
      -artifact_prefix="/dehors/artifacts/$cible/" -max_total_time="$secondes" \
      -max_len=65536 -timeout=20 -rss_limit_mb=3000 -print_final_stats=1 \
      > "$dehors/journaux/$cible-$n.txt" 2>&1 || echo "✗ $cible" &
  done
done
wait
rate=0
for cible in "$@"; do
  total=0
  for n in $(seq "$(combien "$cible")"); do
    journal=$dehors/journaux/$cible-$n.txt
    fois=$(sed -n 's/^stat::number_of_executed_units: *//p' "$journal")
    total=$((total + ${fois:-0}))
    if grep -aq "SUMMARY\|panicked" "$journal"; then
      rate=1
      grep -am3 -A4 "panicked\|SUMMARY" "$journal" | cut -c1-300
    fi
  done
  echo "$cible : $total essais"
done
# Près de trois gigaoctets, qui ne servent plus s'il n'y a rien à rejouer.
[ $rate = 1 ] || rm -rf "$dehors/construit"
exit $rate
