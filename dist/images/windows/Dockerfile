# De quoi construire la version Windows sans Windows, pour l'essayer. Celle qui est
# publiée est construite par GitHub, avec les outils de Microsoft.
FROM debian:trixie-slim
RUN apt-get update && apt-get install -y --no-install-recommends \
    gcc g++ libc6-dev gcc-mingw-w64-x86-64-posix g++-mingw-w64-x86-64-posix nasm curl ca-certificates \
 && rm -rf /var/lib/apt/lists/*
ARG RUST
ENV RUSTUP_HOME=/rustup PATH=/rustup/bin:/usr/bin:/bin
RUN curl --proto '=https' --tlsv1.2 -fsS https://sh.rustup.rs -o /tmp/rustup.sh \
 && CARGO_HOME=/rustup sh /tmp/rustup.sh -y --no-modify-path --profile minimal --default-toolchain "$RUST" --target x86_64-pc-windows-gnu \
 && chmod -R a+rX /rustup
