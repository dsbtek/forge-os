# syntax=docker/dockerfile:1

FROM scratch AS cargo_cache

FROM rust:1-bookworm AS builder

WORKDIR /build

# Cache dependency compilation separately from application source.
COPY Cargo.toml Cargo.lock ./
RUN --mount=type=bind,from=cargo_cache,target=/tmp/cargo-cache \
    mkdir -p src && printf 'fn main() {}\n' > src/main.rs \
    && if [ -d /tmp/cargo-cache/registry ]; then \
        mkdir -p /usr/local/cargo && cp -a /tmp/cargo-cache/registry /usr/local/cargo/registry; \
        cargo build --release --locked --offline; \
    else \
        cargo build --release --locked; \
    fi \
    && rm -rf src

# Build the real binary.
COPY src ./src
RUN --mount=type=bind,from=cargo_cache,target=/tmp/cargo-cache \
    touch src/main.rs \
    && if [ -d /usr/local/cargo/registry ]; then \
        cargo build --release --locked --offline; \
    else \
        cargo build --release --locked; \
    fi

FROM debian:bookworm-slim AS runtime

RUN apt-get update \
    && apt-get install -y --no-install-recommends \
        ca-certificates \
        pipewire-bin \
        pulseaudio-utils \
        alsa-utils \
        libasound2-plugins \
        espeak-ng \
    && rm -rf /var/lib/apt/lists/* \
    && useradd --create-home --uid 1000 --shell /bin/sh forgeos \
    && mkdir -p /app /data /run/user/1000 \
    && chown -R forgeos:forgeos /app /data /run/user/1000

WORKDIR /app

COPY --from=builder /build/target/release/forgeos-agent-cli /usr/local/bin/forgeos-agent-cli
RUN ln -s /usr/local/bin/forgeos-agent-cli /usr/local/bin/forgeos

COPY --chown=forgeos:forgeos apps/forge-ui/dist /app/apps/forge-ui/dist
COPY --chown=forgeos:forgeos skills /app/skills
COPY --chmod=755 docker-entrypoint.sh /usr/local/bin/docker-entrypoint.sh

USER forgeos

ENV XDG_DATA_HOME=/data \
    FORGEOS_UI_HOST=0.0.0.0 \
    FORGEOS_UI_PORT=4789

EXPOSE 4789

HEALTHCHECK --interval=15s --timeout=5s --start-period=10s --retries=3 \
    CMD ["forgeos-agent-cli", "service", "health"]

ENTRYPOINT ["/usr/local/bin/docker-entrypoint.sh"]
CMD ["serve"]
