# syntax=docker/dockerfile:1
FROM node:22.23.5-bookworm-slim
WORKDIR /app/plugins/xsec
RUN install -d -o 10001 -g 10001 /var/lib/arbitern-plugins/xsec
COPY plugins/opportunities/arb-supervisor.mjs plugins/opportunities/core-client.mjs ../opportunities/
COPY plugins/opportunities/panel/host-client.mjs ../opportunities/panel/
COPY web/control-ui/public/monitors/xsec.html /app/web/control-ui/public/monitors/
COPY plugins/xsec/server.mjs plugins/xsec/bridge.mjs ./
USER 10001:10001
EXPOSE 8791
ENV ARB_SUPERVISOR_ARGS='["/app/plugins/xsec/server.mjs"]'
ENTRYPOINT ["node", "/app/plugins/opportunities/arb-supervisor.mjs"]
