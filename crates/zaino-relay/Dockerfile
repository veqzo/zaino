FROM rust:1.100.1-bookworm@sha256:ee8a3230f0354f37138a93947f3e75893448215e160623e125340aa2da114b1d AS builder
WORKDIR /build
COPY Cargo.toml Cargo.lock ./
COPY crates ./crates
RUN cargo build --locked --release -p zaino-relay

FROM debian:bookworm-slim@sha256:8fc23199a66929a35c183c2592c022cd5a99f07fd512fc0e1b9cee4b7329fe2c
ENV MALLOC_ARENA_MAX=2
WORKDIR /app
COPY --from=builder /build/target/release/zaino-relay /app/
USER 65532:65532
HEALTHCHECK CMD ["bash", "-ec", "exec 3<>/dev/tcp/127.0.0.1/${ZAINO_RELAY_BIND##*:}"]
ENTRYPOINT ["/app/zaino-relay"]
