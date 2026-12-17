# syntax=docker/dockerfile:1

FROM rust:1.100-bookworm AS builder
WORKDIR /build

COPY Cargo.toml Cargo.lock ./
COPY crates ./crates
COPY themes ./themes

RUN --mount=type=cache,target=/usr/local/cargo/registry \
    --mount=type=cache,target=/usr/local/cargo/git \
    --mount=type=cache,target=/build/target \
    cargo build --release --locked -p bw-cli \
    && cp /build/target/release/boardwright /usr/local/bin/boardwright

FROM debian:bookworm-slim AS runtime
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

