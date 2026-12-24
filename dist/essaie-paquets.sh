#!/bin/bash
# Vérifie que les programmes construits par paquets.sh démarrent là où ils le doivent,
# n'ont besoin de rien d'imprévu, et ne disent rien de l'ordinateur qui les a construits.
set -euo pipefail
cd "$(dirname "$0")/../target/paquets"
version=$(sed -n 's/^version = "\(.*\)"/\1/p' ../../Cargo.toml | head -1)
rate=0
echec() { echo "✗ $*"; rate=1; }

essaie() { # <programme> <image>…
  local fichier=$1; shift
  for image in "$@"; do
    local dit; dit=$(docker run --rm --network none -v "$PWD/$fichier:/p:ro" "$image" /p version 2>&1) || true
    if [[ $dit == *" $version" ]]; then echo "✓ $fichier sur $image"; else echec "$fichier sur $image : $dit"; fi
  done
}

for programme in ova ova-server; do
  [ -f $programme-linux-x86_64 ] && essaie $programme-linux-x86_64 almalinux:8 debian:bullseye-slim ubuntu:20.04 fedora:latest
  [ -f $programme-linux-x86_64-statique ] && essaie $programme-linux-x86_64-statique alpine:3.22 debian:bullseye-slim
done
for fichier in ova*; do
  # Les bibliothèques que tout Linux a, et les chemins des conteneurs.
  if [[ $fichier == *linux-x86_64 ]]; then
    besoins=$(objdump -p "$fichier" | awk '/NEEDED/{print $2}' | grep -vE '^(libc|libm|libgcc_s|libdl|libpthread|librt|ld-linux-x86-64)\.so\.[0-9]+$' || true)
    [ -z "$besoins" ] || echec "$fichier demande $besoins"
    trop=$(objdump -T "$fichier" | grep -oE 'GLIBC_2\.[0-9]+' | sort -t. -k2 -n -u | tail -1)
    echo "  $fichier : ${trop/_/ } au moins"
  fi
  # Sous Windows, celles du système ; pas celles du compilateur.
  if [[ $fichier == *.exe ]] && grep -aqiE 'lib(stdc\+\+|gcc|winpthread)[-_a-z0-9]*\.dll|vcruntime[0-9]+\.dll' "$fichier"; then
    echec "$fichier demande une bibliothèque du compilateur"
  fi
  if grep -aqE '/home/|/Users/|/root/' "$fichier"; then
    echec "$fichier contient un chemin personnel : $(grep -aoE '(/home|/Users|/root)/[[:alnum:]_./-]{1,60}' "$fichier" | sort -u | head -3 | tr '\n' ' ')"
  fi
done
exit $rate
