# syntax=docker/dockerfile:1

FROM rust:1.95-trixie@sha256:f49565f188ee00bc2a18dd418183f2c5f23ef7d6e691890517ed341a598f67c3 AS builder
RUN apt-get update && apt-get install -y --no-install-recommends \
    cmake \
    pkg-config \
    && rm -rf /var/lib/apt/lists/*
WORKDIR /src
COPY Cargo.toml Cargo.lock LICENSE THIRD-PARTY-LICENSES ./
COPY config ./config
COPY schemas ./schemas
COPY docs/benutzerhandbuch.md docs/user-guide.md ./docs/
COPY desktop-shell/icon.svg ./desktop-shell/icon.svg
COPY crates ./crates
RUN cargo build --release --locked -p kalnor --bin kalnor \
    && strip target/release/kalnor

FROM debian:trixie-slim@sha256:faa19aad47c2bab02ff384beff2e98af8a452d6a089015a639b502e123d48979 AS runtime
RUN apt-get update && apt-get install -y --no-install-recommends \
    bubblewrap \
    ca-certificates \
    git \
    && rm -rf /var/lib/apt/lists/* \
    && useradd --create-home --uid 1000 --shell /bin/sh kalnor \
    && install -d -m 0700 -o kalnor -g kalnor \
        /home/kalnor/.config/kalnor \
        /home/kalnor/.local/state/kalnor \
        /home/kalnor/Kalnor/Allgemein \
        /home/kalnor/workspace

COPY --from=builder /src/target/release/kalnor /usr/local/bin/kalnor
COPY LICENSE /usr/share/doc/kalnor/LICENSE
COPY THIRD-PARTY-LICENSES /usr/share/doc/kalnor/THIRD-PARTY-LICENSES
COPY docs/lizenzen.md /usr/share/doc/kalnor/lizenzen.md
COPY crates/kalnor/src/web/schrift/OFL.txt /usr/share/doc/kalnor/OFL.txt
COPY crates/kalnor/src/web/vendor/xterm/LICENSE /usr/share/doc/kalnor/xterm-LICENSE

USER kalnor
WORKDIR /home/kalnor
ENV HOME=/home/kalnor \
    KALNOR_CONFIG=/home/kalnor/.config/kalnor \
    KALNOR_DATA=/home/kalnor/.local/state/kalnor

EXPOSE 8760
HEALTHCHECK --interval=30s --timeout=5s --start-period=5s --retries=3 \
    CMD ["sh", "-c", "test -s \"$KALNOR_DATA/web/port\""]
CMD ["kalnor", "web", "serve", "--bind", "0.0.0.0", "--port", "8760", "--allow-host", "127.0.0.1", "--allow-host", "localhost"]
