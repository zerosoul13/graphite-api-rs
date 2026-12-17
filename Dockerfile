FROM rust:1.100.1-bookworm AS builder
WORKDIR /src
COPY Cargo.toml Cargo.lock ./
COPY crates crates
RUN cargo build --locked --release --bin graphite-api

FROM debian:bookworm-slim
RUN apt-get update \
 && apt-get install -y --no-install-recommends ca-certificates curl \
 && rm -rf /var/lib/apt/lists/* \
 && useradd --system --uid 10001 --no-create-home graphite-api
COPY --from=builder /src/target/release/graphite-api /usr/local/bin/graphite-api
USER graphite-api
EXPOSE 8080/tcp
ENTRYPOINT ["/usr/local/bin/graphite-api"]
