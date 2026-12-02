# syntax=docker/dockerfile:1

FROM rust:1.99.1-bookworm AS notifications-builder

RUN apt-get update \
    && apt-get install --yes --no-install-recommends rsync \
    && rm -rf /var/lib/apt/lists/*

WORKDIR /src
COPY Cargo.toml Cargo.lock rust-toolchain.toml /input/
COPY apps/ /input/apps/
COPY crates/ /input/crates/

RUN --mount=type=cache,id=arbitern-notifications-cargo-registry,target=/usr/local/cargo/registry,sharing=locked \
    --mount=type=cache,id=arbitern-notifications-cargo-git,target=/usr/local/cargo/git,sharing=locked \
    --mount=type=cache,id=arbitern-notifications-cargo-workspace,target=/src,sharing=locked \
    --mount=type=cache,id=arbitern-notifications-cargo-target,target=/src/target,sharing=locked \
    rsync -a --checksum --no-times --delete --exclude=/target/ /input/ /src/ \
    && cargo build --release -p arb-notifications --jobs 1 \
    && mkdir -p /out \
    && cp /src/target/release/arb-notifications /out/arb-notifications

FROM node:22.23.5-bookworm-slim

RUN apt-get update \
    && apt-get install --yes --no-install-recommends ca-certificates \
    && rm -rf /var/lib/apt/lists/* \
    && groupadd --system --gid 10001 arbitern \
    && useradd --system --uid 10001 --gid 10001 --home-dir /var/lib/arbitern-plugins/notifications --shell /usr/sbin/nologin arbitern \
    && mkdir -p /app/panel /var/lib/arbitern-plugins/notifications \
    && chown -R arbitern:arbitern /app /var/lib/arbitern-plugins/notifications

COPY --from=notifications-builder /out/arb-notifications /usr/local/bin/arb-notifications
COPY plugins/opportunities/arb-supervisor.mjs /plugin/arb-supervisor.mjs
COPY plugins/notifications/panel/ /app/panel/

USER arbitern:arbitern
WORKDIR /app
ENV ARB_SUPERVISOR_EXECUTABLE=/usr/local/bin/arb-notifications \
    ARB_SUPERVISOR_ARGS=[] \
    NOTIFICATIONS_PANEL_DIR=/app/panel \
    NOTIFICATIONS_DATA_DIR=/var/lib/arbitern-plugins/notifications \
    PORT=8789

EXPOSE 8789
VOLUME ["/var/lib/arbitern-plugins/notifications"]
ENTRYPOINT ["node", "/plugin/arb-supervisor.mjs"]
