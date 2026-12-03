# The Pons cloud host: ponsd serving remote clients, with git, tailscale,
# cloudflared and (optionally) the Claude Code and Codex CLIs. Build from the repo root:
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
# Tailscale mode (the default for an owner without a domain). Bump the
# version and both checksums together, from
# https://pkgs.tailscale.com/stable/tailscale_<version>_<arch>.tgz.sha256
ARG TAILSCALE_VERSION=1.104.7
ARG TAILSCALE_SHA256_AMD64=e56693ff74a64f2591b7e819c280635a100aae1ddfb0ef058fcd052b7cd8d16c
ARG TAILSCALE_SHA256_ARM64=d6bed2720310b328b861f943d7b4016c5358a9bad60575eb51e8143b79068484
# 1 adds Node.js and the Claude Code and Codex CLIs, so the host can run agents.
ARG WITH_AGENTS=0
RUN apt-get update \
 && apt-get install -y --no-install-recommends ca-certificates curl git openssh-client tini \
 && arch="$(dpkg --print-architecture)" \
 && curl -fsSL -o /tmp/cloudflared.deb \
      "https://github.com/cloudflare/cloudflared/releases/download/${CLOUDFLARED_VERSION}/cloudflared-linux-${arch}.deb" \
 && dpkg -i /tmp/cloudflared.deb \
 && rm /tmp/cloudflared.deb \
 && case "$arch" in \
      amd64) ts_sha="$TAILSCALE_SHA256_AMD64" ;; \
      arm64) ts_sha="$TAILSCALE_SHA256_ARM64" ;; \
      *) echo "no pinned tailscale checksum for $arch" >&2; exit 1 ;; \
    esac \
 && curl -fsSL -o /tmp/tailscale.tgz \
      "https://pkgs.tailscale.com/stable/tailscale_${TAILSCALE_VERSION}_${arch}.tgz" \
 && echo "${ts_sha}  /tmp/tailscale.tgz" | sha256sum -c - \
 && tar -xzf /tmp/tailscale.tgz -C /tmp \
 && install -m 0755 "/tmp/tailscale_${TAILSCALE_VERSION}_${arch}/tailscale" "/tmp/tailscale_${TAILSCALE_VERSION}_${arch}/tailscaled" /usr/local/bin/ \
 && rm -rf /tmp/tailscale.tgz "/tmp/tailscale_${TAILSCALE_VERSION}_${arch}" \
 && if [ "$WITH_AGENTS" = "1" ]; then \
      apt-get install -y --no-install-recommends nodejs npm \
      && npm install -g @anthropic-ai/claude-code @openai/codex \
      && npm cache clean --force; \
    fi \
 && rm -rf /var/lib/apt/lists/* \
 && useradd --uid 10001 --create-home --home-dir /data --shell /bin/bash pons \
 && install -d -o pons -g pons -m 0755 /var/run/tailscale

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
