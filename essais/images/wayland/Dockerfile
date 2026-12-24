# Le portail de sway refuse de filmer un écran sans carte graphique : on le
# reconstruit sans cette exigence, que seul un écran d'essai rencontre.
FROM ova-essai-pipewire AS construit
RUN sed -i 's/^Types: deb$/Types: deb deb-src/' /etc/apt/sources.list.d/debian.sources \
 && apt-get update && apt-get install -y --no-install-recommends \
    dpkg-dev meson ninja-build gcc pkg-config python3 \
 && apt-get build-dep -y --no-install-recommends xdg-desktop-portal-wlr
WORKDIR /src
RUN apt-get source xdg-desktop-portal-wlr
COPY sans-carte.py /sans-carte.py
RUN cd xdg-desktop-portal-wlr-*/ && python3 /sans-carte.py \
 && meson setup b -Dman-pages=disabled -Dwerror=false && ninja -C b \
 && cp b/xdg-desktop-portal-wlr /portail
FROM ova-essai-pipewire
COPY --from=construit /portail /usr/libexec/xdg-desktop-portal-wlr
