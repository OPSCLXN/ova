# Le serveur d'Ova dans un conteneur, à partir du programme déjà construit :
#
#   dist/paquets.sh statique
#   docker build -t ova-server -f dist/serveur.Dockerfile target/paquets
#
# Pour s'en servir : docs/SERVEUR.md.
FROM alpine:3.22
RUN apk add --no-cache ca-certificates tzdata \
 && adduser -D -H -u 10001 ova-server \
 && mkdir -m 700 /donnees && chown ova-server /donnees
COPY ova-server-linux-x86_64-statique /usr/local/bin/ova-server
USER ova-server
ENV OVA_STATE_DIR=/donnees
VOLUME /donnees
EXPOSE 25565/udp
ENTRYPOINT ["ova-server"]
