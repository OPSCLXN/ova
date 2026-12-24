#!/bin/bash
# Essais réels du son, de la caméra et des écrans, sans jamais toucher à ceux de
# l'ordinateur : tout se passe dans des conteneurs sans réseau, avec de faux
# appareils. Voir essais/LISEZMOI.md.
set -euo pipefail
cd "$(dirname "$0")/.."
projet=$PWD
sortie=$projet/target/essais

usage() {
  cat <<'FIN'
essais/essais.sh images            construire les images des conteneurs (une fois)
essais/essais.sh son               jouer et entendre, avec PipeWire
essais/essais.sh x11               filmer un écran et des fenêtres X11
essais/essais.sh wayland           filmer un écran sous sway
essais/essais.sh gnome             filmer un écran sous GNOME
essais/essais.sh gnome fenetre     … une fenêtre
essais/essais.sh gnome refus       … quand la personne refuse
essais/essais.sh camera            filmer la caméra d'essai du noyau
essais/essais.sh tout              tout cela, à la suite
Les images filmées et les journaux sont gardés dans target/essais.
FIN
}

# Le programme de test `$1` de ova-media, construit.
essai() {
  cargo test -q -p ova-media --test "$1" --no-run --message-format=json 2>/dev/null \
    | grep -o "\"executable\":\"[^\"]*/$1-[^\"]*\"" | tail -1 | cut -d'"' -f4
}

# Un dossier neuf pour ce qu'un essai laisse derrière lui.
dossier() {
  mkdir -p "$sortie"
  mktemp -d "$sortie/$1-XXXX"
}

# Un conteneur sans réseau, jeté ensuite : dossier, image, options…, `--`, commande.
conteneur() {
  local d=$1 image=$2; shift 2
  local options=()
  while [ "$1" != -- ]; do options+=("$1"); shift; done; shift
  docker run --rm --init --network none --user "$(id -u):$(id -g)" \
    -e HOME=/essai -v "$d:/essai" "${options[@]}" "ova-essai-$image" "$@"
}

images() {
  for i in pipewire wayland gnome x11 camera; do
    echo "image ova-essai-$i"
    docker build -q -t "ova-essai-$i" "$projet/essais/images/$i"
  done
}

son() {
  local d b; d=$(dossier son); b=$(essai sound)
  mkdir -m 700 "$d/run"
  cat > "$d/essai.sh" <<'FIN'
export XDG_RUNTIME_DIR=/essai/run
pipewire > /essai/pipewire.log 2>&1 &
sleep 0.3
wireplumber > /essai/wireplumber.log 2>&1 &
pipewire-pulse > /essai/pulse.log 2>&1 &
for _ in $(seq 50); do pactl info > /dev/null 2>&1 && break; sleep 0.1; done
pactl load-module module-null-sink sink_name=nul > /dev/null
export PULSE_SERVER=unix:/essai/run/pulse/native
timeout 100 /programme --ignored --nocapture
FIN
  conteneur "$d" pipewire -v "$b:/programme:ro" -- dbus-run-session -- sh /essai/essai.sh
}

x11() {
  local d b; d=$(dossier x11); b=$(essai screen)
  cat > "$d/essai.sh" <<'FIN'
export DISPLAY=:7
Xvfb :7 -screen 0 "${TAILLE:-1920x1080}x24" +extension Composite +extension RANDR > /essai/x.log 2>&1 &
for _ in $(seq 50); do xdpyinfo > /dev/null 2>&1 && break; sleep 0.1; done
openbox > /dev/null 2>&1 &
sleep 0.7
xsetroot -solid "#c02020" -cursor_name left_ptr
compte() { xterm -T "$1" -bg "$2" -fg white -geometry "$3" -e sh -c 'while :; do date +%N; sleep 0.02; done' & }
compte "Bleue" "#2030c0" 80x24+100+100
sleep 0.5
compte "Verte · accents éà" "#20a030" 100x30+150+150
sleep 1.5
xdotool mousemove 140 160
OVA_IMAGES=/essai OVA_COULEUR=192,32,32 timeout 100 /programme --ignored --nocapture --test-threads=1
FIN
  conteneur "$d" x11 -e TAILLE -e LANG=C.UTF-8 -v "$b:/programme:ro" -- sh /essai/essai.sh
  echo "images : $d"
}

wayland() {
  local d b; d=$(dossier wayland); b=$(essai screen)
  mkdir -m 700 "$d/run"
  mkdir -p "$d/.config/sway" "$d/.config/xdg-desktop-portal-wlr"
  cat > "$d/.config/xdg-desktop-portal-wlr/config" <<'FIN'
[screencast]
max_fps=30
output_name=HEADLESS-1
chooser_type=none
FIN
  cat > "$d/.config/sway/config" <<'FIN'
output HEADLESS-1 resolution 1920x1080 position 0,0
output * bg #c02020 solid_color
for_window [app_id=".*"] floating enable
exec foot --title Bleue --window-size-pixels 640x400 --override colors.background=2030c0 sh -c "while :; do date +%N; sleep 0.02; done"
FIN
  cat > "$d/essai.sh" <<'FIN'
export XDG_RUNTIME_DIR=/essai/run XDG_CURRENT_DESKTOP=sway XDG_SESSION_TYPE=wayland
export WLR_BACKENDS=headless WLR_LIBINPUT_NO_DEVICES=1 WLR_RENDERER=pixman
pipewire > /essai/pipewire.log 2>&1 &
sleep 0.5
wireplumber > /essai/wireplumber.log 2>&1 &
sway > /essai/sway.log 2>&1 &
sleep 2.5
export WAYLAND_DISPLAY=$(ls "$XDG_RUNTIME_DIR" | grep "^wayland-[0-9]*$" | head -1)
dbus-update-activation-environment WAYLAND_DISPLAY XDG_CURRENT_DESKTOP XDG_RUNTIME_DIR 2> /dev/null
/usr/libexec/xdg-desktop-portal-wlr > /essai/portail-sway.log 2>&1 &
sleep 0.5
/usr/libexec/xdg-desktop-portal > /essai/portail.log 2>&1 &
sleep 1
OVA_SECONDES=2 OVA_IMAGES=/essai OVA_COULEUR=192,32,32 timeout 100 /programme --ignored --nocapture --test-threads=1
FIN
  conteneur "$d" wayland -v "$b:/programme:ro" -- dbus-run-session -- sh /essai/essai.sh
  echo "images : $d"
}

gnome() {
  local d b; d=$(dossier gnome); b=$(essai screen)
  mkdir -m 700 "$d/run"
  local fenetre="" refus=""
  case ${1:-} in fenetre) fenetre=1;; refus) refus=1;; esac
  cat > "$d/essai.sh" <<'FIN'
export XDG_RUNTIME_DIR=/essai/run XDG_CURRENT_DESKTOP=essai XDG_SESSION_TYPE=wayland LIBGL_ALWAYS_SOFTWARE=1
pipewire > /essai/pipewire.log 2>&1 &
sleep 0.5
wireplumber > /essai/wireplumber.log 2>&1 &
mutter --headless --wayland --no-x11 --virtual-monitor 1920x1080 > /essai/mutter.log 2>&1 &
sleep 4
export WAYLAND_DISPLAY=$(ls "$XDG_RUNTIME_DIR" | grep "^wayland-[0-9]*$" | head -1)
foot --title Bleue --window-size-pixels 640x400 --override colors.background=2030c0 \
  sh -c "while :; do date +%N; sleep 0.02; done" > /essai/foot.log 2>&1 &
sleep 1.5
python3 /portail-essai.py > /essai/portail-essai.log 2>&1 &
sleep 0.5
/usr/libexec/xdg-desktop-portal > /essai/portail.log 2>&1 &
sleep 1
OVA_IMAGES=/essai timeout 100 /programme --ignored --nocapture --test-threads=1
FIN
  conteneur "$d" gnome -e FENETRE=$fenetre -e REFUS=$refus -v "$b:/programme:ro" -- dbus-run-session -- sh /essai/essai.sh 2>&1 \
    | tee "$d/essai.log" || [ -n "$refus" ]
  # Rien à montrer : le test échoue, et doit dire pourquoi.
  [ -z "$refus" ] || grep "vous n'avez rien choisi à montrer" "$d/essai.log"
  echo "images : $d"
}

camera() {
  local d b noyau; d=$(dossier camera); b=$(essai camera); noyau=$(uname -r)
  [ -r "/boot/vmlinuz-$noyau" ] || { echo "noyau illisible : /boot/vmlinuz-$noyau" >&2; exit 1; }
  cat > "$d/essai.sh" <<'FIN'
set -e
r=/tmp/racine
mkdir -p $r/bin $r/modules $r/proc $r/sys $r/dev $r/tmp
cp /bin/busybox $r/bin/busybox
i=10
/sbin/modprobe -S "$NOYAU" --show-depends vivid | awk '{print $2}' | while read -r m; do
  cp "$m" "$r/modules/$i-$(basename "$m")"; i=$((i+1))
done
cp /programme $r/bin/essai
ldd /programme | grep -o '/[^ ]*' | while read -r l; do mkdir -p "$r$(dirname "$l")"; cp -L "$l" "$r$l"; done
cat > $r/init <<'INIT'
#!/bin/busybox sh
/bin/busybox --install -s /bin 2>/dev/null
export PATH=/bin
mount -t proc p /proc; mount -t sysfs s /sys; mount -t devtmpfs d /dev
for m in /modules/*.ko; do
  case $m in *vivid*) insmod $m n_devs=1 node_types=0x1 input_types=0x0 num_inputs=1 no_error_inj=1;; *) insmod $m;; esac
done
/bin/essai --ignored --nocapture --test-threads=1
echo "SORTIE $?"
poweroff -f
INIT
chmod +x $r/init
(cd $r && find . | cpio -o -H newc --quiet) > /tmp/initrd
timeout 170 qemu-system-x86_64 -M pc -cpu max -smp 4 -m 1500 -nographic -no-reboot \
  -kernel /noyau -initrd /tmp/initrd -append "console=ttyS0 panic=-1 quiet rdinit=/init" | tee /essai/machine.log
grep -q "SORTIE 0" /essai/machine.log
FIN
  conteneur "$d" camera -e NOYAU="$noyau" -v "/boot/vmlinuz-$noyau:/noyau:ro" -v /lib/modules:/lib/modules:ro \
    -v "$b:/programme:ro" -- bash /essai/essai.sh
}

case ${1:-} in
  images|son|x11|wayland|camera) "$1";;
  gnome) gnome "${2:-}";;
  tout) son; x11; wayland; gnome; gnome fenetre; gnome refus; camera;;
  *) usage; [ $# = 0 ];;
esac
