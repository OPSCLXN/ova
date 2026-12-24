# Alpine : ce qui y est construit n'a besoin de rien, pas même d'une bibliothèque C.
ARG RUST
FROM rust:${RUST}-alpine
RUN apk add --no-cache g++ nasm
