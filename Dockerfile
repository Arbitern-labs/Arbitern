# syntax=docker/dockerfile:1

FROM node:22-bookworm AS ui-builder

WORKDIR /src/web/control-ui
COPY web/control-ui/package.json web/control-ui/package-lock.json ./
RUN --mount=type=cache,id=arbitern-npm,target=/root/.npm,sharing=locked \
    npm ci --no-audit --no-fund
COPY web/control-ui/ ./
RUN npm run build

FROM rust:1.91-bookworm AS engine-builder

RUN apt-get update \
    && apt-get install --yes --no-install-recommends rsync \
    && rm -rf /var/lib/apt/lists/*

WORKDIR /src
COPY Cargo.toml Cargo.lock /input/
COPY apps/ /input/apps/
COPY crates/ /input/crates/
# Cargo parallelism adapts to the build host: min(CPUs, available memory / 2 GiB), at least 1.
# A ~2 GB node therefore still builds with 1 job; a dedicated 16-core / 64 GB node uses 16.
# Override with --build-arg CARGO_BUILD_JOBS=N. The value "auto" never changes, so the
# computed number does not invalidate this layer's cache.
ARG CARGO_BUILD_JOBS=auto
# A fresh checkout changes mtimes even for unchanged Rust sources. Keep their
# cached mtimes; changed files (including rollbacks) get the time of this sync.
RUN --mount=type=cache,id=arbitern-cargo-registry,target=/usr/local/cargo/registry,sharing=locked \
    --mount=type=cache,id=arbitern-cargo-git,target=/usr/local/cargo/git,sharing=locked \
    --mount=type=cache,id=arbitern-cargo-workspace,target=/src,sharing=locked \
    --mount=type=cache,id=arbitern-cargo-target,target=/src/target,sharing=locked \
    rsync -a --checksum --no-times --delete --exclude=/target/ /input/ /src/ \
    && jobs="$CARGO_BUILD_JOBS" \
    && if [ "$jobs" = auto ]; then \
         cpus=$(nproc); \
         mem_kb=$(awk '/^MemAvailable:/ {print $2}' /proc/meminfo); \
         limit=$(cat /sys/fs/cgroup/memory.max 2>/dev/null || cat /sys/fs/cgroup/memory/memory.limit_in_bytes 2>/dev/null || echo max); \
         case "$limit" in ''|max|*[!0-9]*) ;; *) [ $((limit / 1024)) -lt "$mem_kb" ] && mem_kb=$((limit / 1024)) ;; esac; \
         by_mem=$((mem_kb / 2097152)); \
         jobs=$(( cpus < by_mem ? cpus : by_mem )); \
         [ "$jobs" -ge 1 ] || jobs=1; \
         echo "cargo jobs: $jobs (cpus=$cpus, available_mem_kb=$mem_kb)"; \
       fi \
    && cargo build --release -p arb-engine --jobs "$jobs" \
    && mkdir -p /out \
    && cp /src/target/release/arb-engine /out/arb-engine

FROM debian:bookworm-slim

RUN apt-get update \
    && apt-get install --yes --no-install-recommends ca-certificates \
    && rm -rf /var/lib/apt/lists/* \
    && groupadd --system --gid 10001 arbitern \
    && useradd --system --uid 10001 --gid 10001 --home-dir /data --shell /usr/sbin/nologin arbitern \
    && mkdir -p /app/web/control-ui /app/configs /data \
    && chown -R arbitern:arbitern /data

COPY --from=engine-builder /out/arb-engine /usr/local/bin/arb-engine
COPY --from=ui-builder /src/web/control-ui/dist /app/web/control-ui/dist
COPY configs/markets.json configs/strategy.json /app/configs/

USER arbitern
WORKDIR /app
ENV ARBITERN_CONTROL_HOST=0.0.0.0 \
    ARBITERN_AUTH_REQUIRED=true \
    ARBITERN_CONTROL_DATA_DIR=/data \
    ARBITERN_CONTROL_UI_DIR=/app/web/control-ui/dist

EXPOSE 8787
VOLUME ["/data"]
ENTRYPOINT ["/usr/local/bin/arb-engine", "/app/configs/markets.json", "/app/configs/strategy.json"]
