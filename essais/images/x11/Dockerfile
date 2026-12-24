# Un écran X11 qui n'existe qu'en mémoire.
FROM debian:bookworm-slim
RUN apt-get update && apt-get install -y --no-install-recommends \
    xvfb x11-utils x11-xserver-utils xterm openbox xdotool procps \
 && rm -rf /var/lib/apt/lists/*
