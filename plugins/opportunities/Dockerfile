# syntax=docker/dockerfile:1
FROM node:22.23.5-bookworm-slim AS panel-builder
WORKDIR /plugin
COPY package.json package-lock.json ./
RUN --mount=type=cache,id=arbitern-opportunities-npm,target=/root/.npm,sharing=locked npm ci
COPY tsconfig.json vite.config.mjs ./
COPY panel/ panel/
RUN npm run build

FROM node:22.23.5-bookworm-slim
WORKDIR /plugin
RUN install -d -o 10001 -g 10001 /var/lib/arbitern-plugins/opportunities
COPY --from=panel-builder /plugin/dist/ dist/
COPY arb-supervisor.mjs server.mjs core-client.mjs opportunities.mjs ./
USER 10001:10001
EXPOSE 8788
ENTRYPOINT ["node", "/plugin/arb-supervisor.mjs"]
