# syntax=docker/dockerfile:1

FROM rust:1.100-bookworm@sha256:348bbd81d9ca743b08e1093f830fb4c0460cedbf34e99689bb8f68872a33efd8 AS builder
WORKDIR /build

# 1. Dependency pre-compile layer: copy manifests only and build third-party crates once.
#    When only workspace Rust code changes, Docker & BuildKit reuse this compiled layer so
#    small fixes recompile only the touched crate(s) and relink.
COPY Cargo.toml Cargo.lock ./
COPY crates/bw-bbcode/Cargo.toml crates/bw-bbcode/Cargo.toml
COPY crates/bw-core/Cargo.toml crates/bw-core/Cargo.toml
COPY crates/bw-db/Cargo.toml crates/bw-db/Cargo.toml
COPY crates/bw-plugins/Cargo.toml crates/bw-plugins/Cargo.toml
COPY crates/bw-web/Cargo.toml crates/bw-web/Cargo.toml
COPY crates/bw-cli/Cargo.toml crates/bw-cli/Cargo.toml
COPY crates/bw-import/Cargo.toml crates/bw-import/Cargo.toml
COPY crates/bw-import-smf/Cargo.toml crates/bw-import-smf/Cargo.toml
COPY crates/bw-import-phpbb/Cargo.toml crates/bw-import-phpbb/Cargo.toml
COPY crates/bw-import-mybb/Cargo.toml crates/bw-import-mybb/Cargo.toml
COPY crates/bw-import-discourse/Cargo.toml crates/bw-import-discourse/Cargo.toml
COPY crates/bw-import-xenforo/Cargo.toml crates/bw-import-xenforo/Cargo.toml

RUN mkdir -p \
      crates/bw-bbcode/src crates/bw-core/src crates/bw-db/src \
      crates/bw-plugins/src crates/bw-web/src crates/bw-cli/src \
      crates/bw-import/src crates/bw-import-smf/src crates/bw-import-phpbb/src \
      crates/bw-import-mybb/src crates/bw-import-discourse/src crates/bw-import-xenforo/src \
    && for c in bw-bbcode bw-core bw-db bw-plugins bw-web bw-import bw-import-smf bw-import-phpbb bw-import-mybb bw-import-discourse bw-import-xenforo; do \
         echo "pub fn _dep_stub() {}" > "crates/${c}/src/lib.rs"; \
       done \
    && echo "fn main() {}" > crates/bw-cli/src/main.rs

RUN --mount=type=cache,target=/usr/local/cargo/registry \
    --mount=type=cache,target=/usr/local/cargo/git \
    --mount=type=cache,target=/build/target \
    cargo build --release --locked -p bw-cli

# 2. Copy real workspace sources & themes, bump mtimes, and build final binary incrementally.
COPY crates ./crates
COPY themes ./themes

RUN --mount=type=cache,target=/usr/local/cargo/registry \
    --mount=type=cache,target=/usr/local/cargo/git \
    --mount=type=cache,target=/build/target \
    find crates -name '*.rs' -exec touch {} + \
    && cargo build --release --locked -p bw-cli \
    && cp /build/target/release/boardwright /usr/local/bin/boardwright

FROM debian:bookworm-slim@sha256:e67eeead736ff7bbe258ef088bff683635c561b1fcfefad0806c1df4ab49ce0e AS runtime
LABEL org.opencontainers.image.source="https://github.com/BlueBlock/boardwright" \
      org.opencontainers.image.description="Boardwright classic bulletin-board forum" \
      org.opencontainers.image.licenses="MIT OR Apache-2.0"

RUN apt-get update \
    && apt-get install -y --no-install-recommends ca-certificates curl \
    && rm -rf /var/lib/apt/lists/* \
    && useradd --uid 10001 --system --create-home --home-dir /var/lib/boardwright boardwright

WORKDIR /var/lib/boardwright
COPY --from=builder /usr/local/bin/boardwright /usr/local/bin/boardwright
COPY --chown=boardwright:boardwright themes ./themes

RUN mkdir -p /var/lib/boardwright/data /var/lib/boardwright/plugins \
    && chown -R boardwright:boardwright /var/lib/boardwright

USER 10001:10001
EXPOSE 8080

HEALTHCHECK --interval=30s --timeout=5s --start-period=15s --retries=3 \
  CMD curl -fsS http://127.0.0.1:8080/healthz || exit 1

ENTRYPOINT ["/usr/local/bin/boardwright"]
CMD ["serve"]
