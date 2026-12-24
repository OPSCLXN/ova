# Un bureau Wayland sans carte graphique, et PipeWire sans carte son.
FROM debian:trixie-slim
RUN apt-get update && apt-get install -y --no-install-recommends \
    sway pipewire pipewire-bin pipewire-pulse wireplumber pulseaudio-utils \
    xdg-desktop-portal xdg-desktop-portal-wlr dbus dbus-user-session \
    foot fonts-dejavu-core procps grim ca-certificates \
 && rm -rf /var/lib/apt/lists/*
RUN useradd -u 1000 -m essai
