#!/bin/bash
# Construit les programmes à distribuer, dans des conteneurs : le résultat ne dépend pas
# de l'ordinateur, et ne contient aucun de ses chemins. Demande Docker.
#
#   dist/paquets.sh                     tout
#   dist/paquets.sh glibc               Linux, pour les distributions courantes
#   dist/paquets.sh statique            Linux, qui n'a besoin de rien
#   dist/paquets.sh windows             Windows, pour l'essayer
#
# Le résultat est dans target/paquets.
set -euo pipefail
cd "$(dirname "$0")/.."
projet=$PWD
sortie=$projet/target/paquets
rust=$(sed -n 's/^channel *= *"\(.*\)"/\1/p' rust-toolchain.toml)
depot=${CARGO_HOME:-$HOME/.cargo}/registry
mkdir -p "$sortie" "$depot"

# construit <image> <cible> <fin des noms> [options de docker…]
construit() {
  local image=$1 cible=$2 fin=$3; shift 3
  local dehors=$projet/target/paquets-$image exe=""
  case $cible in *windows*) exe=.exe;; esac
  mkdir -p "$dehors"
  docker build -q --build-arg "RUST=$rust" -t "ova-paquets-$image" "$projet/dist/images/$image" > /dev/null
  docker run --rm --init --user "$(id -u):$(id -g)" \
    -v "$projet:/ova:ro" -v "$dehors:/cible" -v "$depot:/cargo/registry" -w /ova \
    -e HOME=/tmp -e CARGO_HOME=/cargo -e CARGO_TARGET_DIR=/cible -e RUSTUP_TOOLCHAIN="$rust" \
    -e OVA_UPDATE_URL "$@" \
    "ova-paquets-$image" \
    cargo build --release --locked --target "$cible" -p ova-client -p ova-server
  for programme in ova ova-server; do
    install -m 755 "$dehors/$cible/release/$programme$exe" "$sortie/$programme-$fin$exe"
  done
  rm -rf "$dehors" # près d'un gigaoctet, pour une chose rare
}

glibc() {
  # La bibliothèque C++ est mise dedans : tout le monde ne l'a pas.
  local ici=/opt/rh/gcc-toolset-14/root/usr/lib/gcc/x86_64-redhat-linux/14
  construit glibc x86_64-unknown-linux-gnu linux-x86_64 \
    -e CXXSTDLIB=static=stdc++ -e RUSTFLAGS="-L native=$ici"
}

statique() {
  construit statique x86_64-unknown-linux-musl linux-x86_64-statique
}

windows() {
  local gnu=x86_64-w64-mingw32
  # La bibliothèque C++ dedans, comme sous Linux.
  local ici=/usr/lib/gcc/$gnu/14-posix
  construit windows x86_64-pc-windows-gnu windows-x86_64 \
    -e CXXSTDLIB_x86_64_pc_windows_gnu=static=stdc++ \
    -e CC_x86_64_pc_windows_gnu=$gnu-gcc-posix -e CXX_x86_64_pc_windows_gnu=$gnu-g++-posix \
    -e CARGO_TARGET_X86_64_PC_WINDOWS_GNU_LINKER=$gnu-gcc-posix \
    -e CARGO_TARGET_X86_64_PC_WINDOWS_GNU_RUSTFLAGS="-L native=$ici -C link-arg=-static"
}

[ $# -gt 0 ] || set -- glibc statique windows
for quoi in "$@"; do
  case $quoi in
    glibc|statique|windows) "$quoi";;
    *) echo "inconnu : $quoi (glibc, statique, windows)" >&2; exit 1;;
  esac
done
ls -l "$sortie"
