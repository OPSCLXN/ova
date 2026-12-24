#!/bin/sh
# Installe le serveur d'Ova sur un Linux qui a systemd, ou le met à jour.
#
#   sudo sh installer-serveur.sh                    la dernière version publiée
#   sudo sh installer-serveur.sh ./ova-server       ce fichier
#   sudo sh installer-serveur.sh --retirer          retire le programme, garde les données
#
# Ce qu'il met en place, et rien d'autre :
#   /usr/local/bin/ova-server                 le programme
#   /etc/systemd/system/ova-server.service    le service, démarré avec l'ordinateur
#   /etc/ova-server.env                       les réglages ; jamais touchés s'ils existent
#   /var/lib/ova-server                       les comptes, les messages, les fichiers, les clés
#   un utilisateur système « ova-server », qui n'a accès qu'à ce dossier
set -eu

programme=/usr/local/bin/ova-server
service=/etc/systemd/system/ova-server.service
reglages=/etc/ova-server.env
donnees=/var/lib/ova-server
source=${OVA_UPDATE_URL:-https://github.com/OPSCLXN/ova/releases/latest/download}
cle=RWRp2JeccKFT5+bAD/rHbxTf6xDU4BPNELkLNVatzOsq+OMDPE0SF4Xd

echec() { echo "installer-serveur : $*" >&2; exit 1; }

[ "$(id -u)" = 0 ] || echec "à lancer en administrateur : sudo sh $0 $*"
[ "$(uname -s)" = Linux ] || echec "ce script est pour Linux"
[ -d /run/systemd/system ] || echec "cet ordinateur n'utilise pas systemd : voir docs/SERVEUR.md"

if [ "${1:-}" = --retirer ]; then
  systemctl disable --now ova-server 2>/dev/null || true
  rm -f "$service" "$programme"
  systemctl daemon-reload
  echo "Le serveur est retiré. Restent vos données ($donnees) et vos réglages ($reglages)."
  exit 0
fi

# Ce qu'on installe, vérifié avant d'y toucher.
travail=$(mktemp -d)
trap 'rm -rf "$travail"' EXIT
if [ -n "${1:-}" ]; then
  [ -f "$1" ] || echec "$1 : introuvable"
  cp "$1" "$travail/ova-server"
else
  [ "$(uname -m)" = x86_64 ] || echec "rien n'est publié pour $(uname -m) : construisez le programme et donnez son fichier"
  prends() {
    if command -v curl > /dev/null; then curl -fsSL --retry 3 -o "$travail/$1" "$source/$1"
    else wget -q -O "$travail/$1" "$source/$1"; fi || echec "téléchargement impossible : $source/$1"
  }
  echo "Téléchargement…"
  prends SHA256SUMS; prends SHA256SUMS.minisig
  if command -v minisign > /dev/null; then
    (cd "$travail" && minisign -Vqm SHA256SUMS -P "$cle") || echec "la signature n'est pas celle des auteurs d'Ova"
  else
    echo "(minisign n'est pas installé : la signature n'est pas vérifiée, seulement les sommes.)"
  fi
  # Le second n'a besoin de rien : pour les systèmes trop vieux, ou sans glibc.
  for nom in ova-server-linux-x86_64 ova-server-linux-x86_64-statique; do
    prends "$nom"
    (cd "$travail" && grep " $nom\$" SHA256SUMS | sha256sum -c --quiet -) || echec "le fichier reçu est abîmé"
    mv "$travail/$nom" "$travail/ova-server"
    chmod 755 "$travail/ova-server"
    if "$travail/ova-server" version > /dev/null 2>&1; then break; fi
  done
fi
chmod 755 "$travail/ova-server"
version=$("$travail/ova-server" version) || echec "ce programme ne fonctionne pas sur cet ordinateur"

id ova-server > /dev/null 2>&1 || \
  useradd --system --user-group --home-dir "$donnees" --no-create-home --shell /usr/sbin/nologin ova-server
# D'un coup : le serveur qui tourne garde l'ancien jusqu'à son redémarrage.
install -m 755 "$travail/ova-server" "$programme.nouveau"
mv "$programme.nouveau" "$programme"

if [ ! -e "$reglages" ]; then
  cat > "$reglages" <<'FIN'
# Réglages du serveur d'Ova. Après un changement : systemctl restart ova-server
# Toutes les possibilités : ova-server help
# Retirez le # au début d'une ligne pour qu'elle compte.

# Le nom ou l'adresse par où l'on vous joint : il figure dans le lien à donner.
#OVA_PUBLIC_HOST=ova.exemple.fr

# Le nom du serveur, montré à tout le monde.
#OVA_NAME=Ova

# L'adresse et le port où écouter, en UDP.
#OVA_ADDR=0.0.0.0:25565

# Accepter de nouveaux comptes : non, une fois que tout le monde a le sien.
#OVA_OPEN_REGISTRATION=oui

# L'envoi d'e-mails, pour vérifier les adresses et rendre un mot de passe oublié.
# Sans lui, les codes s'écrivent dans le journal : journalctl -u ova-server
#OVA_SMTP_HOST=smtp.exemple.fr
#OVA_SMTP_USER=ova@exemple.fr
#OVA_SMTP_PASSWORD=
#OVA_MAIL_FROM=Ova <ova@exemple.fr>
FIN
  chown root:ova-server "$reglages"
  chmod 640 "$reglages"
fi

cat > "$service" <<'FIN'
[Unit]
Description=Serveur Ova
Documentation=https://github.com/OPSCLXN/ova
After=network-online.target
Wants=network-online.target

[Service]
Type=notify
User=ova-server
Group=ova-server
Environment=OVA_STATE_DIR=/var/lib/ova-server
EnvironmentFile=-/etc/ova-server.env
ExecStart=/usr/local/bin/ova-server
# Une grosse base peut être longue à adapter à une nouvelle version.
TimeoutStartSec=infinity
Restart=on-failure
RestartSec=3
LimitNOFILE=65536
StateDirectory=ova-server
StateDirectoryMode=0700
UMask=0077

# Il n'a besoin que du réseau et de son dossier.
CapabilityBoundingSet=
LockPersonality=yes
MemoryDenyWriteExecute=yes
NoNewPrivileges=yes
PrivateDevices=yes
PrivateTmp=yes
PrivateUsers=yes
ProcSubset=pid
ProtectClock=yes
ProtectControlGroups=yes
ProtectHome=yes
ProtectHostname=yes
ProtectKernelLogs=yes
ProtectKernelModules=yes
ProtectKernelTunables=yes
ProtectProc=invisible
ProtectSystem=strict
RestrictAddressFamilies=AF_INET AF_INET6 AF_UNIX AF_NETLINK
RestrictNamespaces=yes
RestrictRealtime=yes
RestrictSUIDSGID=yes
SystemCallArchitectures=native
SystemCallFilter=@system-service
SystemCallFilter=~@privileged @resources

[Install]
WantedBy=multi-user.target
FIN

systemctl daemon-reload
systemctl enable --quiet ova-server
# Ne répond qu'une fois le serveur prêt, ou en échec.
systemctl restart ova-server || {
  journalctl -u ova-server -t ova-server -n 3 -o cat --no-pager >&2 || true
  echec "le serveur ne démarre pas : voir ci-dessus, ou journalctl -u ova-server"
}

lien=$("$programme" lien)
echo
echo "$version est installé, et démarrera avec l'ordinateur."
echo
echo "Le lien à donner :"
echo "  $lien"
case $lien in *ADRESSE-DU-SERVEUR*)
  echo "où il reste à mettre votre adresse : OVA_PUBLIC_HOST, dans $reglages";;
esac
echo
echo "Réglages    $reglages, puis : systemctl restart ova-server"
echo "Journal     journalctl -u ova-server"
echo "Mise à jour $programme maj && systemctl restart ova-server"
port=${lien%%#*}; port=${port##*:}; port=${port%%/*}
echo
echo "Le port $port doit être ouvert en UDP, sur cet ordinateur et sur votre box."
if command -v ufw > /dev/null && LC_ALL=C ufw status 2>/dev/null | grep -q "Status: active"; then
  echo "  ufw allow $port/udp"
elif command -v firewall-cmd > /dev/null && firewall-cmd --state > /dev/null 2>&1; then
  echo "  firewall-cmd --permanent --add-port=$port/udp && firewall-cmd --reload"
fi
