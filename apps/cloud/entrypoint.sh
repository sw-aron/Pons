#!/usr/bin/env bash
# Start a Pons cloud host: configure ponsd from the environment, then run
# ponsd and (with TUNNEL_TOKEN) cloudflared. If either exits, the container
# exits, so the platform restarts it.
#
# Environment (secrets come from the platform's secret store, never a file
# in the repo):
#   PONS_OWNER_TOKEN       required: the owner's device token (pons_ + 64 hex);
#                          stored as token "owner" with admin scope (hash only)
#   TUNNEL_TOKEN           Cloudflare Tunnel token (terraform output tunnel_token)
#   PONS_CF_TEAM_DOMAIN    with PONS_CF_AUD: require Cloudflare Access assertions
#   PONS_CF_AUD            the Access application's AUD tag
#   GITHUB_TOKEN           optional: lets the host clone, fetch and push GitHub
#                          repos over https (kept in a 0600 file, not the env)
#   PONS_GIT_NAME, PONS_GIT_EMAIL  author of commits the host makes
#   PONS_LISTEN            default 127.0.0.1:7878
set -euo pipefail

export HOME="${HOME:-/data}"
export PONS_HOME="${PONS_HOME:-$HOME/.pons}"
export PONS_REPOS_DIR="${PONS_REPOS_DIR:-$HOME/repos}"
listen="${PONS_LISTEN:-127.0.0.1:7878}"
mkdir -p "$PONS_HOME" "$PONS_REPOS_DIR"
chmod 700 "$PONS_HOME"

log() { echo "pons-cloud: $*" >&2; }

if [ -z "${PONS_OWNER_TOKEN:-}" ]; then
  log "PONS_OWNER_TOKEN is not set; make one with: echo pons_\$(openssl rand -hex 32)"
  exit 1
fi
pons remote token import --name owner --scope admin --from-env PONS_OWNER_TOKEN >/dev/null
unset PONS_OWNER_TOKEN
log "owner token stored (hash only)"

if [ -n "${PONS_CF_TEAM_DOMAIN:-}" ] && [ -n "${PONS_CF_AUD:-}" ]; then
  pons daemon serve-remote --listen "$listen" \
    --cf-team-domain "$PONS_CF_TEAM_DOMAIN" --cf-aud "$PONS_CF_AUD" >/dev/null
  log "Cloudflare Access assertions required ($PONS_CF_TEAM_DOMAIN)"
else
  pons daemon serve-remote --listen "$listen" --no-cf-access >/dev/null
  log "WARNING: Cloudflare Access is off (set PONS_CF_TEAM_DOMAIN and PONS_CF_AUD); only device tokens protect ponsd"
fi

git config --global user.name "${PONS_GIT_NAME:-Pons Cloud}"
git config --global user.email "${PONS_GIT_EMAIL:-pons-cloud@localhost}"
git config --global init.defaultBranch main

if [ -n "${GITHUB_TOKEN:-}" ]; then
  umask 077
  printf '%s' "$GITHUB_TOKEN" > "$PONS_HOME/github-token"
  umask 022
  git config --global credential.https://github.com.helper \
    '!f() { test "$1" = get || exit 0; echo username=x-access-token; printf "password=%s\n" "$(cat "$PONS_HOME/github-token")"; }; f'
  unset GITHUB_TOKEN GH_TOKEN
  log "GitHub https credentials configured"
fi

pids=()
cleanup() { kill "${pids[@]}" 2>/dev/null || true; }
trap cleanup TERM INT EXIT

ponsd &
pids+=("$!")

if [ -n "${TUNNEL_TOKEN:-}" ]; then
  tunnel="$TUNNEL_TOKEN"
  unset TUNNEL_TOKEN
  TUNNEL_TOKEN="$tunnel" cloudflared tunnel --no-autoupdate run &
  pids+=("$!")
  unset tunnel
  log "cloudflared started"
else
  log "TUNNEL_TOKEN is not set: ponsd is only reachable on $listen inside this machine"
fi

set +e
wait -n
status=$?
log "a process exited ($status); stopping"
exit "$status"
