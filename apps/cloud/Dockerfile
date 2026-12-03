# The Pons cloud host: ponsd serving remote clients, with git, cloudflared
# and (optionally) the Claude Code and Codex CLIs. Build from the repo root:
#
#   docker build -f apps/cloud/Dockerfile -t pons-cloud .
#
# See apps/cloud/README.md.

FROM rust:1-bookworm AS build
WORKDIR /src
COPY . .
RUN cargo build --release --locked -p pons-cli -p pons-daemon \
 && strip target/release/pons target/release/ponsd

FROM debian:bookworm-slim
ARG CLOUDFLARED_VERSION=2025.11.1
# 1 adds Node.js and the Claude Code and Codex CLIs, so the host can run agents.
ARG WITH_AGENTS=0
RUN apt-get update \
 && apt-get install -y --no-install-recommends ca-certificates curl git openssh-client tini \
 && arch="$(dpkg --print-architecture)" \
 && curl -fsSL -o /tmp/cloudflared.deb \
      "https://github.com/cloudflare/cloudflared/releases/download/${CLOUDFLARED_VERSION}/cloudflared-linux-${arch}.deb" \
 && dpkg -i /tmp/cloudflared.deb \
 && rm /tmp/cloudflared.deb \
 && if [ "$WITH_AGENTS" = "1" ]; then \
      apt-get install -y --no-install-recommends nodejs npm \
      && npm install -g @anthropic-ai/claude-code @openai/codex \
      && npm cache clean --force; \
    fi \
 && rm -rf /var/lib/apt/lists/* \
 && useradd --uid 10001 --create-home --home-dir /data --shell /bin/bash pons

COPY --from=build /src/target/release/pons /src/target/release/ponsd /usr/local/bin/
COPY apps/cloud/entrypoint.sh /usr/local/bin/pons-cloud-entrypoint

USER pons
ENV HOME=/data \
    PONS_HOME=/data/.pons \
    PONS_REPOS_DIR=/data/repos \
    PONS_LISTEN=127.0.0.1:7878
WORKDIR /data
VOLUME /data

HEALTHCHECK --interval=30s --timeout=5s --start-period=20s \
  CMD curl -fsS "http://${PONS_LISTEN}/v1/health" || exit 1

ENTRYPOINT ["/usr/bin/tini", "--", "/usr/local/bin/pons-cloud-entrypoint"]
