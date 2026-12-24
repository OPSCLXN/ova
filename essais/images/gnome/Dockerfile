# Le bureau de GNOME, sans écran ni carte graphique ; portail-essai.py accepte de
# filmer à la place de la personne qui clique d'habitude.
FROM ova-essai-pipewire
RUN apt-get update && apt-get install -y --no-install-recommends \
    mutter libgl1-mesa-dri libegl-mesa0 python3-dbus python3-gi gir1.2-glib-2.0 \
    gsettings-desktop-schemas dconf-service libglib2.0-bin \
 && rm -rf /var/lib/apt/lists/*
COPY portail-essai.py /portail-essai.py
RUN printf '[portal]\nDBusName=org.freedesktop.impl.portal.desktop.essai\nInterfaces=org.freedesktop.impl.portal.ScreenCast;\nUseIn=essai\n' \
      > /usr/share/xdg-desktop-portal/portals/essai.portal \
 && printf '[preferred]\ndefault=essai\n' > /usr/share/xdg-desktop-portal/essai-portals.conf
