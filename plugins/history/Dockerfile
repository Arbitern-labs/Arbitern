# syntax=docker/dockerfile:1

FROM rust:1.99.1-bookworm AS history-builder

RUN apt-get update \
    && apt-get install --yes --no-install-recommends rsync \
    && rm -rf /var/lib/apt/lists/*

WORKDIR /src
COPY Cargo.toml Cargo.lock rust-toolchain.toml /input/
COPY apps/ /input/apps/
COPY crates/ /input/crates/

RUN --mount=type=cache,id=arbitern-history-cargo-registry,target=/usr/local/cargo/registry,sharing=locked \
    --mount=type=cache,id=arbitern-history-cargo-git,target=/usr/local/cargo/git,sharing=locked \
    --mount=type=cache,id=arbitern-history-cargo-workspace,target=/src,sharing=locked \
    --mount=type=cache,id=arbitern-history-cargo-target,target=/src/target,sharing=locked \
    rsync -a --checksum --no-times --delete --exclude=/target/ /input/ /src/ \
    && cargo build --release -p arb-history --jobs 1 \
    && mkdir -p /out \
    && cp /src/target/release/arb-history /out/arb-history

FROM node:22.23.5-bookworm-slim

RUN apt-get update \
    && apt-get install --yes --no-install-recommends ca-certificates \
    && rm -rf /var/lib/apt/lists/* \
    && groupadd --system --gid 10001 arbitern \
    && useradd --system --uid 10001 --gid 10001 --home-dir /var/lib/arbitern-plugins/history --shell /usr/sbin/nologin arbitern \
    && mkdir -p /app/panel /var/lib/arbitern-plugins/history \
    && chown -R arbitern:arbitern /app /var/lib/arbitern-plugins/history

COPY --from=history-builder /out/arb-history /usr/local/bin/arb-history
COPY plugins/opportunities/arb-supervisor.mjs /plugin/arb-supervisor.mjs
COPY plugins/history/panel/ /app/panel/

USER arbitern:arbitern
WORKDIR /app
ENV ARB_SUPERVISOR_EXECUTABLE=/usr/local/bin/arb-history \
    ARB_SUPERVISOR_ARGS=[] \
    HISTORY_PANEL_DIR=/app/panel \
    HISTORY_DATA_DIR=/var/lib/arbitern-plugins/history \
    PORT=8790

EXPOSE 8790
VOLUME ["/var/lib/arbitern-plugins/history"]
ENTRYPOINT ["node", "/plugin/arb-supervisor.mjs"]
