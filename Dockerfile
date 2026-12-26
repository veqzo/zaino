FROM rust:1.100.1-bookworm AS build
WORKDIR /src
COPY Cargo.toml Cargo.lock ./
COPY crates/ crates/
RUN cargo build --locked --release -p zaino-daemon --bin zaino-daemon

FROM debian:bookworm-slim
RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates git openssh-client \
    && rm -rf /var/lib/apt/lists/*

ARG ZAINO_UID=1000
ARG ZAINO_GID=1000
RUN groupadd --gid "$ZAINO_GID" zaino \
    && useradd --create-home --uid "$ZAINO_UID" --gid zaino zaino \
    && install -d -m 0700 -o zaino -g zaino /workspaces /var/lib/zaino \
        /home/zaino/.claude /home/zaino/.gemini /home/zaino/.codex /home/zaino/.zaino \
        /home/zaino/.config /home/zaino/.config/opencode \
        /home/zaino/.local /home/zaino/.local/share /home/zaino/.local/share/opencode \
        /home/zaino/.local/state /home/zaino/.local/state/opencode
COPY --from=build /src/target/release/zaino-daemon /usr/local/bin/
ENV HOME=/home/zaino \
    CLAUDE_CONFIG_DIR=/home/zaino/.claude \
    CODEX_HOME=/home/zaino/.codex \
    ZAINO_CONTAINER=1 \
    ZAINO_DATA_DIR=/var/lib/zaino \
    ZAINO_CONFIG_DIR=/var/lib/zaino/config \
    ZAINO_WORKSPACE_ROOT=/workspaces
USER zaino
WORKDIR /home/zaino
STOPSIGNAL SIGINT
HEALTHCHECK CMD ["bash", "-c", "exec 3<>/dev/tcp/127.0.0.1/7432"]
ENTRYPOINT ["zaino-daemon"]
CMD ["serve", "--allow-remote-bind"]
