# Un Linux de 2018 (glibc 2.28), encore entretenu : ce qui y est construit marche sur
# toutes les distributions courantes. Le compilateur, lui, est récent.
FROM almalinux:8
RUN dnf install -y --enablerepo=powertools gcc-toolset-14-gcc-c++ nasm \
 && dnf clean all
ARG RUST
ENV RUSTUP_HOME=/rustup PATH=/rustup/bin:/opt/rh/gcc-toolset-14/root/usr/bin:/usr/bin:/bin
RUN curl --proto '=https' --tlsv1.2 -fsS https://sh.rustup.rs -o /tmp/rustup.sh \
 && CARGO_HOME=/rustup sh /tmp/rustup.sh -y --no-modify-path --profile minimal --default-toolchain "$RUST" \
 && chmod -R a+rX /rustup
