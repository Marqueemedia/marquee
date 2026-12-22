# syntax=docker/dockerfile:1.7

# -----------------------------------------------------------------------------
# Stage 1: Build Vue 3 + Vite + Tailwind frontend -> ui/dist
# -----------------------------------------------------------------------------
FROM node:24-alpine AS ui-builder
WORKDIR /src/ui

COPY ui/package.json ui/package-lock.json* ui/.npmrc* ./
RUN --mount=type=cache,target=/root/.npm \
    if [ -f package-lock.json ]; then npm ci; else npm install; fi

COPY ui/ ./
RUN npm run build

# -----------------------------------------------------------------------------
# Stage 2: Plan & cache Rust workspace dependencies with cargo-chef (100% rustls)
# -----------------------------------------------------------------------------
FROM lukemathwalker/cargo-chef:latest-rust-1-trixie AS chef
WORKDIR /src
RUN apt-get update \
    && apt-get install -y --no-install-recommends lld cmake \
    && rm -rf /var/lib/apt/lists/*
ENV RUSTFLAGS="-C link-arg=-fuse-ld=lld"

FROM chef AS planner
COPY Cargo.toml Cargo.lock* changelog.json ./
COPY ui/package.json ./ui/package.json
COPY crates ./crates
RUN cargo chef prepare --recipe-path recipe.json

# -----------------------------------------------------------------------------
# Stage 3: Build Rust single binary with cached deps & embedded ui/dist
# -----------------------------------------------------------------------------
FROM chef AS rust-builder
ARG CARGO_PROFILE_RELEASE_LTO=thin
ARG MARQUEE_GIT_SHA=""
ARG MARQUEE_GIT_BRANCH=""
ENV CARGO_PROFILE_RELEASE_LTO=${CARGO_PROFILE_RELEASE_LTO} \
    MARQUEE_GIT_SHA=${MARQUEE_GIT_SHA} \
    MARQUEE_GIT_BRANCH=${MARQUEE_GIT_BRANCH}
COPY --from=planner /src/recipe.json recipe.json
RUN --mount=type=cache,target=/usr/local/cargo/registry,sharing=locked \
    --mount=type=cache,target=/usr/local/cargo/git,sharing=locked \
    cargo chef cook --release --locked --bin marquee --recipe-path recipe.json

COPY Cargo.toml Cargo.lock* changelog.json ./
COPY ui/package.json ./ui/package.json
COPY crates ./crates
COPY --from=ui-builder /src/ui/dist ./ui/dist

RUN --mount=type=cache,target=/usr/local/cargo/registry,sharing=locked \
    --mount=type=cache,target=/usr/local/cargo/git,sharing=locked \
    cargo build --release --locked --bin marquee

# -----------------------------------------------------------------------------
# Stage 4: Minimal cross-platform runtime (non-root PUID/PGID, /config, TZ)
# -----------------------------------------------------------------------------
FROM debian:trixie-slim AS runtime

LABEL org.opencontainers.image.title="Marquee v2" \
      org.opencontainers.image.description="Self-contained media management platform with community-grade auth and reverse-proxy reliability" \
      org.opencontainers.image.source="https://github.com/Marqueemedia/marquee" \
      org.opencontainers.image.licenses="AGPL-3.0-or-later"

ARG RUNTIME_APT_CACHE_BUST=1
RUN : "${RUNTIME_APT_CACHE_BUST}" \
    && export DEBIAN_FRONTEND=noninteractive \
    && apt-get update \
    && apt-get dist-upgrade -y --no-install-recommends \
    && apt-get install -y --no-install-recommends ca-certificates tzdata gosu ffmpeg \
    && rm -rf /var/lib/apt/lists/* \
    && groupadd -g 1000 marquee \
    && useradd -u 1000 -g 1000 -d /config -s /usr/sbin/nologin marquee \
    && mkdir -p /config \
    && chown 1000:1000 /config

COPY --from=rust-builder /src/target/release/marquee /usr/local/bin/marquee
COPY docker/entrypoint.sh /usr/local/bin/entrypoint.sh
COPY LICENSE THIRD_PARTY_NOTICES.md /usr/share/doc/marquee/
RUN chmod +x /usr/local/bin/entrypoint.sh

# Set MARQUEE_BIND=[::]:9898 for dual-stack IPv6 + IPv4 on hosts with IPv6 enabled.
ENV CONFIG_DIR=/config \
    MARQUEE_BIND=0.0.0.0:9898 \
    PUID=1000 \
    PGID=1000 \
    UMASK=002 \
    TZ=UTC

EXPOSE 9898

HEALTHCHECK --interval=30s --timeout=5s --start-period=30s --retries=3 \
    CMD ["/usr/local/bin/marquee", "healthcheck"]

ENTRYPOINT ["/usr/local/bin/entrypoint.sh"]
CMD ["serve"]
