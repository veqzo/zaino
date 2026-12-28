FROM rust:1.100.1-bookworm AS builder
WORKDIR /build
COPY Cargo.toml Cargo.lock ./
COPY crates ./crates
RUN cargo build --locked --release -p zaino-relay

FROM debian:bookworm-slim
WORKDIR /app
COPY --from=builder /build/target/release/zaino-relay /app/
USER 65532:65532
HEALTHCHECK CMD ["bash", "-ec", "exec 3<>/dev/tcp/127.0.0.1/${ZAINO_RELAY_BIND##*:}"]
ENTRYPOINT ["/app/zaino-relay"]
