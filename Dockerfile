FROM rust:1.91.1-bookworm AS source
WORKDIR /src
COPY Cargo.toml Cargo.lock ./
COPY crates ./crates
COPY frontend ./frontend

FROM source AS build-collector
RUN cargo build --locked --release --package health-collector

FROM source AS build-vault
RUN cargo build --locked --release --package health-vault

FROM debian:bookworm-slim AS runtime
RUN apt-get update \
    && apt-get install --no-install-recommends -y ca-certificates \
    && rm -rf /var/lib/apt/lists/* \
    && groupadd --gid 10001 mesh-health \
    && useradd --uid 10001 --gid 10001 --no-create-home --shell /usr/sbin/nologin mesh-health

FROM runtime AS collector
COPY --from=build-collector /src/target/release/health-collector /usr/local/bin/health-collector
COPY config/collector.container.toml /etc/mesh-health/collector.toml
USER 10001:10001
ENTRYPOINT ["/usr/local/bin/health-collector"]
CMD ["/etc/mesh-health/collector.toml"]

FROM runtime AS vault
RUN apt-get update \
    && apt-get install --no-install-recommends -y curl \
    && rm -rf /var/lib/apt/lists/* \
    && install -d -m 0750 -o 10001 -g 10001 /var/lib/mesh-health
COPY --from=build-vault /src/target/release/health-vault /usr/local/bin/health-vault
COPY config/vault.container.toml /etc/mesh-health/vault.toml
USER 10001:10001
EXPOSE 8080
STOPSIGNAL SIGTERM
HEALTHCHECK --interval=15s --timeout=3s --start-period=5s --retries=3 \
    CMD ["curl", "--fail", "--silent", "--max-time", "2", "http://127.0.0.1:8080/healthz"]
ENTRYPOINT ["/usr/local/bin/health-vault"]
CMD ["/etc/mesh-health/vault.toml"]
