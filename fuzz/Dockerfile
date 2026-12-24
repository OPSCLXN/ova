# Le compilateur « nightly » et clang, dont le fuzzing a besoin. Sans nasm : la version C++
# d'OpenH264 est ainsi surveillée de bout en bout.
FROM debian:trixie-slim
RUN apt-get update && apt-get install -y --no-install-recommends \
    clang llvm libc6-dev make curl ca-certificates \
 && rm -rf /var/lib/apt/lists/*
ENV RUSTUP_HOME=/rustup PATH=/outils/bin:/rustup/bin:/usr/bin:/bin RUSTUP_TOOLCHAIN=nightly-2026-12-20
RUN curl --proto '=https' --tlsv1.2 -fsS https://sh.rustup.rs -o /tmp/rustup.sh \
 && CARGO_HOME=/rustup sh /tmp/rustup.sh -y --no-modify-path --profile minimal --default-toolchain "$RUSTUP_TOOLCHAIN" \
 && CARGO_HOME=/tmp/cargo cargo install cargo-fuzz --version 0.13.2 --locked --root /outils \
 && rm -rf /tmp/cargo && chmod -R a+rX /rustup /outils
