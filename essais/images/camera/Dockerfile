# Une machine virtuelle : la caméra d'essai du noyau n'y touche pas à l'ordinateur.
FROM debian:bookworm-slim
RUN apt-get update && apt-get install -y --no-install-recommends \
    qemu-system-x86 cpio kmod busybox-static procps ca-certificates \
 && rm -rf /var/lib/apt/lists/*
