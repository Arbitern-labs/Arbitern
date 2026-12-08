# syntax=docker/dockerfile:1

FROM debian:bookworm-slim AS deno-downloader

# Keep the pinned release inputs independent of both application builders.
RUN set -eu; \
    version=2.9.8; \
    case "$(dpkg --print-architecture)" in \
      amd64) target=x86_64-unknown-linux-gnu; digest=a39762429792913fe762ef0b59c9cba41dbd38195984da99221a193b13d97b40 ;; \
      arm64) target=aarch64-unknown-linux-gnu; digest=2664fcd6a58a37676449e5750ef2140cd46c18f2bbc08be0e03cbcb26ca4de22 ;; \
      *) echo "Unsupported Deno architecture" >&2; exit 1 ;; \
    esac; \
    apt-get update \
    && apt-get install --yes --no-install-recommends ca-certificates curl unzip \
    && rm -rf /var/lib/apt/lists/* \
    && mkdir -p /out \
    && curl --fail --silent --show-error --location \
        "https://dl.deno.land/release/v${version}/deno-${target}.zip" \
        --output /out/deno.zip \
    && printf '%s  %s\n' "$digest" /out/deno.zip | sha256sum --check --strict \
    && unzip -q /out/deno.zip deno -d /out \
    && rm /out/deno.zip \
    && test -x /out/deno

FROM node:22-bookworm AS ui-builder

WORKDIR /src/web/control-ui
COPY web/control-ui/package.json web/control-ui/package-lock.json ./
RUN --mount=type=cache,id=arbitern-npm,target=/root/.npm,sharing=locked \
    npm ci --no-audit --no-fund
COPY web/control-ui/ ./
# 发布构建通过 BuildKit secret 传入 SENTRY_AUTH_TOKEN，上传前端 source map；
# 未提供时照常构建。token 只在这一步可见，不进入镜像层。
RUN --mount=type=secret,id=sentry_auth_token,env=SENTRY_AUTH_TOKEN npm run build

FROM ui-builder AS plugin-builder

COPY plugins/sdk/ /src/plugins/sdk/
COPY plugins/opportunities/plugin.json plugins/opportunities/*.ts /src/plugins/opportunities/
COPY plugins/opportunities/panel/ /src/plugins/opportunities/panel/
COPY plugins/xsec/plugin.json plugins/xsec/*.ts /src/plugins/xsec/
COPY plugins/xsec/panel/ /src/plugins/xsec/panel/
COPY plugins/notifications/plugin.json plugins/notifications/*.ts /src/plugins/notifications/
COPY plugins/notifications/panel/ /src/plugins/notifications/panel/
RUN node build-plugins.mjs

FROM rust:1.99.1-bookworm AS engine-builder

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
COPY --from=deno-downloader /out/deno /usr/local/bin/deno
COPY --from=ui-builder /src/web/control-ui/dist /app/web/control-ui/dist
COPY configs/markets.json configs/strategy.json /app/configs/
COPY plugins/sdk/ /app/plugins/sdk/
COPY --from=plugin-builder /src/plugins/bundled /app/plugins/bundled

USER arbitern
WORKDIR /app
ARG ARBITERN_VERSION=dev
ENV ARBITERN_CONTROL_HOST=0.0.0.0 \
    ARBITERN_AUTH_REQUIRED=true \
    ARBITERN_CONTROL_DATA_DIR=/data \
    ARBITERN_CONTROL_UI_DIR=/app/web/control-ui/dist \
    ARBITERN_VERSION=$ARBITERN_VERSION

EXPOSE 8787
VOLUME ["/data"]
ENTRYPOINT ["/usr/local/bin/arb-engine", "/app/configs/markets.json", "/app/configs/strategy.json"]
