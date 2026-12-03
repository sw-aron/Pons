#!/usr/bin/env bash
# Start a Pons cloud host: configure ponsd from the environment, then run
# ponsd and the network side in one of two modes. If any of them exits, the
# container exits, so the platform restarts it.
#
#   tailscale   tailscaled (userspace networking, no privileges) joins the
#               owner's tailnet, and `tailscale serve` forwards the tailnet
#               port to ponsd on 127.0.0.1. No domain, no public ports.
#   cloudflare  cloudflared (with TUNNEL_TOKEN) dials out to Cloudflare, and
#               Cloudflare Access sits in front.
#
# The mode is PONS_NETWORK when set; otherwise tailscale when TS_AUTHKEY is
# set or the volume already holds a tailnet identity ($TS_STATE_DIR/
# tailscaled.state, so the key can be dropped after the first start), else
# cloudflare (what images before #109 did).
#
# Environment (secrets come from the platform's secret store, never a file
# in the repo):
#   PONS_OWNER_TOKEN       required: the owner's device token (pons_ + 64 hex);
#                          stored as token "owner" with admin scope (hash only)
#   PONS_NETWORK           tailscale or cloudflare (see above)
#   TS_AUTHKEY             Tailscale auth key; needed only until the host has
#                          joined (written to a 0600 file, never logged or
#                          passed on a command line)
#   TS_HOSTNAME            the host's tailnet name (default pons-cloud)
#   TS_SERVE_PORT          tailnet port clients use (default: ponsd's port)
#   TS_STATE_DIR           tailscaled state (default $HOME/tailscale, on the volume)
#   TS_EXTRA_ARGS          extra `tailscale up` flags (e.g. --advertise-tags=tag:pons)
#   TUNNEL_TOKEN           Cloudflare Tunnel token (terraform output tunnel_token)
#   PONS_CF_TEAM_DOMAIN    with PONS_CF_AUD: require Cloudflare Access assertions
#   PONS_CF_AUD            the Access application's AUD tag
#   GITHUB_TOKEN           optional: lets the host clone, fetch and push GitHub
#                          repos over https (kept in a 0600 file, not the env)
#   PONS_GIT_NAME, PONS_GIT_EMAIL  author of commits the host makes
#   PONS_LISTEN            default 127.0.0.1:7878
#   PONS_FAIL_DELAY        seconds to wait before exiting on a setup error
#                          (default 30), so a restart loop stays slow and the
#                          reason stays at the bottom of the log
set -euo pipefail

export HOME="${HOME:-/data}"
export PONS_HOME="${PONS_HOME:-$HOME/.pons}"
export PONS_REPOS_DIR="${PONS_REPOS_DIR:-$HOME/repos}"
listen="${PONS_LISTEN:-127.0.0.1:7878}"
mkdir -p "$PONS_HOME" "$PONS_REPOS_DIR"
chmod 700 "$PONS_HOME"

log() { echo "pons-cloud: $*" >&2; }

pids=()
# shellcheck disable=SC2329 # run by the trap
cleanup() { [ "${#pids[@]}" -eq 0 ] || kill "${pids[@]}" 2>/dev/null || true; }
trap cleanup TERM INT EXIT

# A setup error: say why, wait a little (so a restart loop is slow and the
# reason is the last thing in the log), then exit non-zero.
fail() {
  log "ERROR: $*"
  sleep "${PONS_FAIL_DELAY:-30}"
  exit 1
}

ts_dir="${TS_STATE_DIR:-$HOME/tailscale}"
network="${PONS_NETWORK:-}"
if [ -z "$network" ]; then
  if [ -n "${TS_AUTHKEY:-}" ] || [ -f "$ts_dir/tailscaled.state" ]; then
    network=tailscale
  else
    network=cloudflare
  fi
fi
case "$network" in
  tailscale | cloudflare) ;;
  *) fail "PONS_NETWORK must be tailscale or cloudflare, not \"$network\"" ;;
esac
log "network mode: $network"

# Take the auth key out of the environment before anything else starts, so
# ponsd and the agents it runs never see it.
ts_keyfile="$ts_dir/authkey"
if [ "$network" = tailscale ]; then
  mkdir -p "$ts_dir"
  chmod 700 "$ts_dir"
  rm -f "$ts_keyfile"
  if [ -n "${TS_AUTHKEY:-}" ]; then
    (umask 077 && printf '%s' "$TS_AUTHKEY" > "$ts_keyfile")
  fi
fi
unset TS_AUTHKEY

if [ -z "${PONS_OWNER_TOKEN:-}" ]; then
  log "PONS_OWNER_TOKEN is not set; make one with: echo pons_\$(openssl rand -hex 32)"
  exit 1
fi
pons remote token import --name owner --scope admin --from-env PONS_OWNER_TOKEN >/dev/null
unset PONS_OWNER_TOKEN
log "owner token stored (hash only)"

if [ "$network" = tailscale ]; then
  # ponsd stays on loopback; `tailscale serve` (below) is the only way in
  # from outside, and only tailnet members reach it.
  case "$listen" in
    127.* | localhost:* | "[::1]:"*) ;;
    *) log "WARNING: PONS_LISTEN=$listen is not loopback; in tailscale mode keep it on 127.0.0.1" ;;
  esac
  pons daemon serve-remote --listen "$listen" --no-cf-access >/dev/null
  if [ -n "${TUNNEL_TOKEN:-}" ]; then
    log "WARNING: TUNNEL_TOKEN is set but ignored in tailscale mode"
  fi
  unset TUNNEL_TOKEN
elif [ -n "${PONS_CF_TEAM_DOMAIN:-}" ] && [ -n "${PONS_CF_AUD:-}" ]; then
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
  # shellcheck disable=SC2016 # expanded by git's shell, not here
  git config --global credential.https://github.com.helper \
    '!f() { test "$1" = get || exit 0; echo username=x-access-token; printf "password=%s\n" "$(cat "$PONS_HOME/github-token")"; }; f'
  unset GITHUB_TOKEN GH_TOKEN
  log "GitHub https credentials configured"
fi

ponsd &
pids+=("$!")

ts_socket="${TS_SOCKET:-/var/run/tailscale/tailscaled.sock}"
ts() { tailscale --socket="$ts_socket" "$@"; }

# BackendState from `tailscale status --json` (Running, NeedsLogin, ...),
# empty while tailscaled isn't answering yet.
ts_state() {
  ts status --json --peers=false 2>/dev/null \
    | sed -n 's/^ *"BackendState": *"\([^"]*\)".*/\1/p' | head -n 1
}

start_tailscale() {
  local hostname="${TS_HOSTNAME:-pons-cloud}"
  local port="${listen##*:}"
  local serve_port="${TS_SERVE_PORT:-$port}"
  local extra=()
  if [ -n "${TS_EXTRA_ARGS:-}" ]; then
    read -r -a extra <<<"$TS_EXTRA_ARGS"
  fi
  mkdir -p "$(dirname "$ts_socket")" 2>/dev/null || true

  tailscaled --tun=userspace-networking --statedir="$ts_dir" --socket="$ts_socket" &
  pids+=("$!")
  local tsd="$!"

  local state=""
  for _ in $(seq 1 60); do
    kill -0 "$tsd" 2>/dev/null || fail "tailscaled exited during startup (see its output above)"
    state="$(ts_state)"
    case "$state" in "" | NoState) sleep 0.5 ;; *) break ;; esac
  done
  [ -n "$state" ] || fail "tailscaled did not answer on $ts_socket within 30s"

  case "$state" in
    NeedsLogin)
      [ -s "$ts_keyfile" ] || fail "this host has not joined a tailnet yet and TS_AUTHKEY is not set. Make an auth key at https://login.tailscale.com/admin/settings/keys and set it as the TS_AUTHKEY secret (see apps/cloud/README.md)."
      log "joining the tailnet as $hostname with TS_AUTHKEY"
      if ! ts up --auth-key="file:$ts_keyfile" --hostname="$hostname" --timeout=60s "${extra[@]}"; then
        rm -f "$ts_keyfile"
        fail "tailscale up failed: the auth key is invalid, expired or already used, or the control server is unreachable. Make a new key and set TS_AUTHKEY again."
      fi
      ;;
    NeedsMachineAuth)
      rm -f "$ts_keyfile"
      fail "the tailnet wants this machine approved: approve $hostname at https://login.tailscale.com/admin/machines, or use a pre-approved auth key"
      ;;
    Running | Starting)
      [ -s "$ts_keyfile" ] && log "already on the tailnet; TS_AUTHKEY is not needed any more (you can remove the secret)"
      ts set --hostname="$hostname" || log "WARNING: could not set the tailnet hostname to $hostname"
      ;;
    *)
      [ -s "$ts_keyfile" ] && log "already joined; TS_AUTHKEY is not needed any more (you can remove the secret)"
      ts up --hostname="$hostname" --timeout=60s "${extra[@]}" \
        || fail "tailscale up failed (state was $state)"
      ;;
  esac
  rm -f "$ts_keyfile"

  for _ in $(seq 1 60); do
    state="$(ts_state)"
    [ "$state" = Running ] && break
    sleep 0.5
  done
  [ "$state" = Running ] || fail "Tailscale did not reach Running (state: ${state:-none})"

  # Raw TCP forward: the tailnet's WireGuard already encrypts and
  # authenticates the peer, and ponsd still wants a device token.
  ts serve --bg --tcp="$serve_port" "tcp://127.0.0.1:$port" >/dev/null \
    || fail "tailscale serve failed to forward port $serve_port to 127.0.0.1:$port"

  local name ip
  name="$(ts status --json --peers=false 2>/dev/null \
    | sed -n 's/^ *"DNSName": *"\([^"]*\)".*/\1/p' | head -n 1)"
  name="${name%.}"
  ip="$(ts ip -4 2>/dev/null | head -n 1)"
  log "on the tailnet: connect with pons cloud connect http://${name:-$ip}:$serve_port (tailnet members only; device tokens still required)"
}

if [ "$network" = tailscale ]; then
  start_tailscale
elif [ -n "${TUNNEL_TOKEN:-}" ]; then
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
