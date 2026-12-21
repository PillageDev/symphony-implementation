# syntax=docker/dockerfile:1
FROM node:24-bookworm-slim AS dashboard-build
WORKDIR /build/dashboard
RUN npm install --global --no-audit --no-fund pnpm@10.33.0
COPY dashboard/package.json dashboard/pnpm-lock.yaml ./
RUN --mount=type=cache,target=/pnpm/store pnpm install --frozen-lockfile --store-dir /pnpm/store
COPY dashboard/ ./
RUN pnpm build

FROM rust:1.92.0-bookworm AS service-build
WORKDIR /build
COPY Cargo.toml Cargo.lock ./
COPY src/ src/
RUN --mount=type=cache,target=/usr/local/cargo/registry \
    --mount=type=cache,target=/usr/local/cargo/git \
    --mount=type=cache,target=/build/target \
    cargo build --locked --release && install -D target/release/symphony /out/symphony

FROM node:24-bookworm-slim
RUN apt-get update \
    && apt-get install -y --no-install-recommends bash ca-certificates curl gh git openssh-client python3 make gcc g++ tini \
    && rm -rf /var/lib/apt/lists/* \
    && npm install --global --omit=dev --no-audit --no-fund @openai/codex@0.175.0 \
    && npm cache clean --force \
    && codex --version \
    && groupadd --gid 11000 symphony \
    && useradd --uid 11000 --gid 11000 --create-home --shell /bin/bash symphony \
    && install -d -m 0700 -o symphony -g symphony /var/lib/symphony \
        /var/lib/symphony/workspaces /var/lib/symphony/codex /var/lib/symphony/state

COPY --from=service-build /out/symphony /usr/local/bin/symphony
COPY --from=dashboard-build /build/dashboard/dist /usr/local/share/symphony/dashboard
COPY deploy/WORKFLOW.md /etc/symphony/WORKFLOW.md

ENV HOME=/home/symphony \
    CODEX_HOME=/var/lib/symphony/codex \
    SYMPHONY_WORKSPACE_ROOT=/var/lib/symphony/workspaces \
    SYMPHONY_MAX_CONCURRENT_AGENTS=16 \
    SYMPHONY_STATE_DIR=/var/lib/symphony/state \
    SYMPHONY_DASHBOARD_DIR=/usr/local/share/symphony/dashboard
USER 11000:11000
WORKDIR /home/symphony
EXPOSE 8080
HEALTHCHECK --interval=30s --timeout=4s --start-period=15s --retries=3 CMD ["curl", "-fsS", "http://127.0.0.1:8080/healthz"]
ENTRYPOINT ["/usr/bin/tini", "--", "/usr/local/bin/symphony"]
CMD ["/etc/symphony/WORKFLOW.md"]
